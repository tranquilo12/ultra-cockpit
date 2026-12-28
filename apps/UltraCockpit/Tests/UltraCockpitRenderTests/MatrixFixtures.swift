import Foundation

@testable import UltraCockpitCore

/// Synthetic daemon states for the visual matrix. Every time is relative to `now`, because the
/// store uses the host clock. All identifiers and values are invented.
struct MatrixFixtures {
    let now = Int64(Date().timeIntervalSince1970)

    static let l4 = CanonicalCalibrationDiagnostic.defaultHardwareKey
    static let tpu = "VARIANT_TPU/V5E1/SHAPE_STANDARD"
    static let activeLease = "lease-7f3a91c2e4b1"
    static let tpuLease = "lease-2c90ab41d7f3"
    static let coolingLease = "lease-91d04b6a2e58"
    static let resolvedLease = "lease-04aa7e13c9d0"
    static let perSubject = "104582913746520183947"
    static let lscSubject = "117936204851093374628"

    // MARK: - Accounts

    private func monitor(
        subject: String, balance: Int64, rate: Int64, assignments: UInt32, readAgo: Int64
    ) -> ColabMonitor {
        let reading = AccountReading(
            observedWallS: now - readAgo, balanceMcu: balance, rateMcuH: rate,
            activeAssignments: assignments)
        let history = [reading] + (1...8).map { sample in
            AccountReading(observedWallS: now - readAgo - Int64(sample * 180),
                           balanceMcu: balance + Int64(sample * 120), rateMcuH: 2_400, activeAssignments: 1)
        }
        return ColabMonitor(
            check: ColabCheck(
                checkedWallS: now - readAgo, auth: "oauth", accountId: subject, stage: "usage",
                issue: nil, reading: reading,
                inventory: ColabInventory(
                    tier: "SUBSCRIPTION_TIER_PRO_PLUS", subscriptionError: nil, runtimes: [], runtimesError: nil,
                    eligible: [
                        "CPU NONE STANDARD", "GPU A100 STANDARD", "GPU G4 STANDARD", "GPU H100 STANDARD",
                        "GPU L4 STANDARD", "GPU T4 STANDARD", "TPU V5E1 STANDARD", "TPU V6E1 STANDARD",
                        "CPU NONE HIGHMEM", "GPU A100 HIGHMEM", "GPU T4 HIGHMEM"
                    ],
                    eligibilityError: nil)),
            historyAccountId: subject, history: history, manual: nil, stale: false,
            storageError: false, maxAgeS: 900, estimatedMinutes: rate > 0 ? 13_320 : nil,
            localReservedMcu: 0, pendingMcu: 0)
    }

    private func quota(_ remaining: UInt8, weekly: UInt8) -> AgyQuotaView {
        let reset = ISO8601DateFormatter().string(
            from: Date(timeIntervalSince1970: TimeInterval(now + 9_000)))
        return AgyQuotaView(
            observedWallS: now - 20, cliVersion: "1.0.16", ok: true,
            summaryLabel: "Gemini \(remaining)% left",
            buckets: [
                AgyQuotaBucketView(
                    id: "gemini-5h", group: "Gemini", window: "5h", remainingPct: remaining,
                    resetIso: reset),
                AgyQuotaBucketView(
                    id: "gemini-weekly", group: "Gemini", window: "weekly", remainingPct: weekly,
                    resetIso: nil),
            ], error: nil)
    }

    private func billing() -> GcpBillingView {
        GcpBillingView(
            observedWallS: now - 30, invoiceMonth: "202612", latestExportTime: nil,
            grossUusd: 4_210_000, creditsUusd: -4_210_000, netUusd: 0, hourlyGrossUusd: 12_000,
            sourceLabel: "BigQuery export",
            topServices: [
                GcpServiceSpendView(
                    serviceName: "Vertex AI", projectId: "sim-quota-project",
                    grossUusd: 3_900_000, creditsUusd: -3_900_000)
            ], error: nil)
    }

    enum AccountState {
        case healthy
        /// The newest reading is older than the monitor allows.
        case blind
        /// The second profile signed in to the same Google account.
        case duplicate
    }

    private static var genericDemoLabels: Bool {
        ProcessInfo.processInfo.environment["ULTRA_DEMO_GENERIC_ACCOUNTS"] == "1"
    }

    func accounts(_ state: AccountState = .healthy, leases: Int = 0) -> [AccountSnapshotView] {
        let rate: Int64 = leases > 0 ? 2_977 : 0
        let readAgo: Int64 = state == .blind ? 1_000 : 8
        let generic = Self.genericDemoLabels
        let firstAlias = generic ? "Account 1" : "Personal"
        let firstCode = generic ? "Account 1" : "PER"
        let secondAlias = generic ? "Account 2" : "LSC"
        let secondCode = generic ? "Account 2" : "LSC"
        let per = AccountSnapshotView(
            profile: AccountProfileView(
                profileId: "per", alias: firstAlias, shortCode: firstCode, displayOrder: 0,
                keychainService: "google-colab-cli", keychainAccount: "oauth_token",
                gcpProjectId: "sim-quota-project", verifiedSubjectId: Self.perSubject),
            colabBalanceRecorded: true, colabAvailableMcu: 742_300, combinedRateMcuH: rate,
            activeLeaseCount: UInt32(leases), gcpSpentUusd: 4_210_000, g1Passed: true,
            g11Passed: true,
            monitor: monitor(
                subject: Self.perSubject, balance: 742_300, rate: rate,
                assignments: UInt32(leases), readAgo: readAgo),
            gcpBilling: billing(),
            agy: AccountAgyStatusView(
                isActiveCliAccount: true, observedWallS: now - 20, quota: quota(82, weekly: 64)))
        let lscSubject = state == .duplicate ? Self.perSubject : Self.lscSubject
        let lsc = AccountSnapshotView(
            profile: AccountProfileView(
                profileId: "lsc", alias: secondAlias, shortCode: secondCode, displayOrder: 1,
                keychainService: "ultra-cockpit.colab", keychainAccount: "lsc",
                verifiedSubjectId: lscSubject),
            duplicateOfProfileId: state == .duplicate ? "per" : nil,
            colabBalanceRecorded: true, colabAvailableMcu: 318_600,
            monitor: monitor(
                subject: lscSubject, balance: 318_600, rate: 0, assignments: 0, readAgo: readAgo),
            agy: AccountAgyStatusView(
                isActiveCliAccount: false, observedWallS: now - 4_000, quota: quota(47, weekly: 71)))
        return [per, lsc]
    }

    // MARK: - Ledger views

    static let ownerLimits: [(String, Int64)] = [
        ("TPSExperiments", 460_000), ("abliteration-studio", 320_000), ("MoneyMatters", 0),
        ("clean-system", 0), ("mag-collector", 0), ("interior-architect", 90_000),
        ("t3code-voice", 40_000), ("KeepApplying", 0), ("ProgramReAcredication", 0),
        ("spice-pdf", 0), ("google-drive-reorganization", 0), ("Parational/litellm-platform", 0),
        ("ultra-cockpit", 50_000),
    ]

    static let genericOwnerLimits: [(String, Int64)] = [
        ("Project 1", 460_000), ("Project 2", 320_000), ("Project 6", 0),
        ("Project 7", 0), ("Project 8", 0), ("Project 3", 90_000),
        ("Project 4", 40_000), ("Project 9", 0), ("Project 10", 0),
        ("Project 11", 0), ("Project 12", 0), ("Project 13", 0),
        ("Project 5", 50_000),
    ]

    var owners: [OwnerBudgetView] {
        let rows = Self.genericDemoLabels ? Self.genericOwnerLimits : Self.ownerLimits
        return rows.map { name, limit in
            OwnerBudgetView(
                ownerId: name, colabUsedMcu: 0, colabReservedMcu: 0, colabRemainingMcu: limit,
                colabLimitMcu: limit, gcpUsedUusd: 0, gcpLimitUusd: 0, flowVideoUsed: 0,
                flowVideoLimit: 0, flowMusicUsed: 0, flowMusicLimit: 0)
        }
    }

    /// Settled, reserved and unresolved CU of the owners that used Colab this month.
    var monthlyUsage: [OwnerMonthlyUsageView] {
        let rows = Self.genericDemoLabels ? Self.genericOwnerLimits : Self.ownerLimits
        let used: [String: (Int64, Int64, Int64)] = Self.genericDemoLabels ? [
            "Project 1": (112_480, 0, 1_240),
            "Project 2": (38_915, 0, 0),
            "Project 3": (6_002, 1_975, 0),
            "Project 5": (1_300, 3_771, 0),
        ] : [
            "TPSExperiments": (112_480, 0, 1_240),
            "abliteration-studio": (38_915, 0, 0),
            "interior-architect": (6_002, 1_975, 0),
            "ultra-cockpit": (1_300, 3_771, 0),
        ]
        return rows.map { name, limit in
            let (settled, reserved, unresolved) = used[name] ?? (0, 0, 0)
            return OwnerMonthlyUsageView(
                owner_id: name, month: "2026-12", colab_settled_mcu: settled,
                colab_reserved_mcu: reserved, colab_unresolved_mcu: unresolved,
                colab_limit_mcu: limit,
                colab_remaining_mcu: limit - settled - reserved - unresolved)
        }
    }

    var settlements: [SettlementRecordView] {
        [
            SettlementRecordView(
                settlement_id: "set-5b1e", lease_id: "lease-5b1e0c2a9f44", profile_id: "per",
                owner_id: "TPSExperiments", reserved_mcu: 7_443, estimated_mcu: 1_240,
                observed_delta_mcu: 0, settled_mcu: 0, unresolved_mcu: 1_240, unattributed_mcu: 0,
                resolved_wall_s: nil),
            SettlementRecordView(
                settlement_id: "set-91d0", lease_id: Self.coolingLease, profile_id: "lsc",
                owner_id: "interior-architect", reserved_mcu: 1_975, estimated_mcu: 581,
                observed_delta_mcu: nil, settled_mcu: 0, unresolved_mcu: 0, unattributed_mcu: 0,
                resolved_wall_s: nil),
            SettlementRecordView(
                settlement_id: "set-04aa", lease_id: Self.resolvedLease, profile_id: "per",
                owner_id: "ultra-cockpit", reserved_mcu: 33_000, estimated_mcu: 3_100,
                observed_delta_mcu: 1_000, settled_mcu: 1_000, unresolved_mcu: 0,
                unattributed_mcu: 0, resolved_wall_s: now - 7_200),
            SettlementRecordView(
                settlement_id: "set-c7d9", lease_id: "lease-c7d92f50b816", profile_id: "per",
                owner_id: "ultra-cockpit", reserved_mcu: 7_443, estimated_mcu: 581,
                observed_delta_mcu: 954, settled_mcu: 300, unresolved_mcu: 0,
                unattributed_mcu: 654, resolved_wall_s: now - 93_000),
        ]
    }

    func lease(
        _ id: String, state: LeaseState, profile: String = "per",
        owner: String = "ultra-cockpit", hardware: String = MatrixFixtures.l4,
        sleep: SleepPolicy = .stopOnSleep, rate: Int64 = 2_977, reserved: Int64 = 3_771,
        label: String = "interactive", stopAgo: Int64? = nil, releaseAgo: Int64? = nil,
        runtime: String? = "uc-7f3a91c2e4b1"
    ) -> RuntimeLeaseV4View {
        RuntimeLeaseV4View(
            lease_id: id, profile_id: profile, owner_id: owner,
            lane: hardware == Self.tpu ? .tpu : .gpu, hardware_key: hardware,
            workload: .interactiveCompute, state: state, sleep_policy: sleep,
            rate_max_mcu_h: rate, reserved_mcu: reserved, ttl_s: 3_600, tail_s: 960,
            created_wall_s: now - 900, deadline_wall_s: now + 2_700,
            stop_requested_wall_s: stopAgo.map { now - $0 },
            release_confirmed_wall_s: releaseAgo.map { now - $0 }, quarantined: false,
            verified_subject_id: profile == "per" ? Self.perSubject : Self.lscSubject,
            runtime_id: runtime, image_version: "2026.12.1", job_label: label)
    }

    /// The v3 form of a lease. The HUD risk check reads it.
    func legacyLease(_ lease: RuntimeLeaseV4View) -> LeaseView {
        LeaseView(
            leaseId: lease.lease_id, accountId: lease.profile_id, ownerId: lease.owner_id,
            lane: .gpu, accelerator: .l4Ada, state: lease.state,
            rateMaxMcuH: lease.rate_max_mcu_h, reservedMcu: lease.reserved_mcu, ttlS: lease.ttl_s,
            tailS: lease.tail_s, createdWallS: lease.created_wall_s,
            releaseConfirmedWallS: lease.release_confirmed_wall_s, jobLabel: lease.job_label)
    }

    func timeline(
        _ id: String, reached: [(StopStage, Int64)], attempts: UInt32 = 1,
        unobserved: Bool = false, manual: Bool = false, cooldown: UInt64? = nil
    ) -> StopTimelineView {
        StopTimelineView(
            lease_id: id,
            events: reached.map { StopStageEventView(stage: $0.0, wall_s: now - $0.1) },
            provider_acceptance_not_observed: unobserved, attempts: attempts,
            manual_action_required: manual, cooldown_remaining_s: cooldown)
    }

    var hardware: [HardwareCatalogItemView] {
        [
            HardwareCatalogItemView(
                hardware_key: Self.l4, lane: .gpu, eligible: true, allocatable: true,
                calibrated_rate_mcu_h: 2_977, observed_vram_mb: 23_034,
                rate_observed_wall_s: now - 5_400),
            HardwareCatalogItemView(
                hardware_key: "VARIANT_GPU/G4/SHAPE_STANDARD", lane: .gpu, eligible: true,
                allocatable: false, calibrated_rate_mcu_h: nil, observed_vram_mb: nil,
                rate_observed_wall_s: nil),
            HardwareCatalogItemView(
                hardware_key: Self.tpu, lane: .tpu, eligible: true, allocatable: false,
                calibrated_rate_mcu_h: nil, observed_vram_mb: nil, rate_observed_wall_s: nil),
        ]
    }

    func approval(
        _ id: String, kind: ApprovalKind, owner: String, ttl: UInt64, ceiling: Int64,
        profile: String = "per"
    ) -> ApprovalSummaryView {
        ApprovalSummaryView(
            approval_id: id, kind: kind, profile_id: profile, owner_id: owner,
            hardware_key: Self.l4, max_ttl_s: ttl, max_reservation_mcu: ceiling,
            expires_wall_s: now + 840, consumed_by_lease_id: nil)
    }

    // MARK: - Gates and doctor

    func gates(_ statuses: [String: GateStatus] = [:]) -> [GateRecordView] {
        (1...12).map { number in
            let id = "G\(number)"
            let status = statuses[id] ?? .pass
            return GateRecordView(
                gateId: id, gateSeq: Int64(number), status: status,
                evidenceSummary: status == .pass ? "Recorded by the daemon" : "No current record",
                detail: "Synthetic gate record",
                verifiedWallS: status == .pending ? nil : now - 3_600 * Int64(number),
                ageLabel: status == .pending ? "never" : "\(number) h ago")
        }
    }

    var doctor: DoctorReport {
        let rows: [(String, String, Bool, String)] = [
            ("network", "litellm-loopback", true, "LiteLLM listens on 127.0.0.1 only"),
            ("network", "cockpit-sockets", true, "Cockpit ports 4010, 4011 and 4012 are loopback only"),
            ("toolchain", "zstd", true, "zstd 1.5.7"),
            ("toolchain", "sqlite-vec", true, "sqlite-vec loads"),
            ("toolchain", "agy", true, "agy 1.0.16"),
            ("credentials", "cred-gcloud", true, "~/.config/gcloud (mode 0700)"),
            ("credentials", "cred-t3", false, "~/.t3/userdata/providers (mode 0755)"),
        ]
        return DoctorReport(
            checkedWallS: now - 120, allPassed: false, macLoopbackOk: true,
            checks: rows.map {
                DoctorCheckView(
                    checkId: $0.1, category: $0.0, ok: $0.2, summary: $0.3,
                    detail: "Synthetic doctor detail")
            })
    }

    // MARK: - Snapshot

    func snapshot(
        sequence: UInt64 = 812, reconciliation: Bool = false,
        accounts: [AccountSnapshotView]? = nil, leases: [RuntimeLeaseV4View] = [],
        timelines: [StopTimelineView] = [], approvals: [ApprovalSummaryView] = [],
        settlements: [SettlementRecordView] = [], gates: [GateRecordView]? = nil,
        alert: String? = nil
    ) -> CockpitSnapshot {
        let open = leases.filter { !$0.state.isTerminal && $0.release_confirmed_wall_s == nil }
        let rate = open.reduce(Int64(0)) { $0 + $1.rate_max_mcu_h }
        let records = gates ?? self.gates()
        let notCurrent = records.filter { $0.status != .pass }.map(\.gateId)
        let reason = reconciliation
            ? "Reconciliation is pending"
            : (notCurrent.isEmpty
                ? "All gates current"
                : "Gates \(notCurrent.joined(separator: ", ")) are not current")
        return CockpitSnapshot(
            protocolVersion: 4, snapshotSeq: sequence, capturedWallS: now, ledgerAgeS: 8,
            daemonConnected: true, reconciliationPending: reconciliation,
            admissionState: reconciliation || !notCurrent.isEmpty ? .hold : .allow,
            admissionReason: reason,
            macBindingStatus: "Loopback only", colabSocketEvidence: .pass,
            colabSocketDetail: "Loopback listeners only",
            activeLeases: open.map(legacyLease), combinedRateMcuH: rate,
            maxCombinedRateMcuH: 18_000, outboxPending: [],
            settlement: SettlementStatusView(
                label: "Settlement clear", cooldownRemainingS: nil, awaitingBalanceRefresh: false),
            allowances: AllowanceSummaryView(
                colabBalanceRecorded: true, colabAvailableMcu: 742_300, colabActiveCapMcu: 920_000,
                colabFloorMcu: 80_000, colabDay83Unlocked: false, oldestTrancheAgeDays: 10,
                gcpSpentUusd: 4_210_000, gcpActiveCapUusd: 36_000_000, gcpHourlyUusd: 12_000,
                gcpHourlyStopUusd: 500_000, flowVideoUsed: 0, flowVideoCap: 9_500,
                flowMusicUsed: 0, flowMusicCap: 29_000, codingWindowLabel: "Gemini 82% left",
                julesDeadlineNote: nil),
            owners: owners, gates: records, benchReceipts: [], doctor: doctor,
            recentEvents: [], agyQuota: quota(82, weekly: 64), gcpBilling: billing(),
            accounts: accounts ?? self.accounts(), runtimeLeases: leases,
            stopTimelines: timelines, settlements: settlements, ownerMonthlyUsage: monthlyUsage,
            hardwareCatalog: hardware, pendingApprovals: approvals, stopWorkerAlert: alert)
    }
}
