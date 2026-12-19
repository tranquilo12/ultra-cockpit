import Foundation

public enum AdmissionBannerState: String, Codable, Equatable, Sendable {
    case allow = "Allow"
    case hold = "Hold"
    case blocked = "Blocked"

    public var displayLabel: String {
        switch self {
        case .allow: return "ALLOW"
        case .hold: return "HOLD"
        case .blocked: return "BLOCKED"
        }
    }
}

public enum SocketEvidenceState: String, Codable, Equatable, Sendable {
    case pass = "Pass"
    case stale = "Stale"
    case violation = "Violation"
    case unknown = "Unknown"
}

public enum GateStatus: String, Codable, Equatable, Sendable {
    case pass = "Pass"
    case fail = "Fail"
    case stale = "Stale"
    case pending = "Pending"

    public var badge: String {
        switch self {
        case .pass: return "PASS"
        case .fail: return "FAIL"
        case .stale: return "STALE"
        case .pending: return "PEND"
        }
    }
}

public enum LaneKind: String, Codable, Equatable, Sendable {
    case gpu = "Gpu"
    case tpu = "Tpu"

    public var shortLabel: String {
        switch self {
        case .gpu: return "GPU"
        case .tpu: return "TPU"
        }
    }
}

public enum Accelerator: String, Codable, Equatable, Sendable {
    case g4Blackwell = "G4Blackwell"
    case a10080G = "A100_80G"
    case l4Ada = "L4Ada"
    case tpuV6e1 = "TpuV6e1"
    case tpuV5e1 = "TpuV5e1"

    public var shortName: String {
        switch self {
        case .g4Blackwell: return "G4"
        case .a10080G: return "A100-80G"
        case .l4Ada: return "L4"
        case .tpuV6e1: return "TPU v6e-1"
        case .tpuV5e1: return "TPU v5e-1"
        }
    }
}

public enum LeaseState: String, Codable, Equatable, Sendable {
    case reserved = "Reserved"
    case starting = "Starting"
    case active = "Active"
    case unknown = "Unknown"
    case stopRequested = "StopRequested"
    case releaseConfirmed = "ReleaseConfirmed"
    case settling = "Settling"
    case released = "Released"
    case voided = "VOIDED"

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        let value = try container.decode(String.self)
        guard let state = Self(rawValue: value == "Voided" ? "VOIDED" : value) else {
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Unknown lease state: \(value)")
        }
        self = state
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(self == .voided ? "Voided" : rawValue)
    }

    public var isTerminal: Bool { self == .released || self == .voided }
    public var holdsReservation: Bool { !isTerminal }

    public var shortLabel: String {
        switch self {
        case .reserved: return "RESERVED"
        case .starting: return "STARTING"
        case .active: return "ACTIVE"
        case .unknown: return "UNKNOWN"
        case .stopRequested: return "STOPPING"
        case .releaseConfirmed: return "REL_CONF"
        case .settling: return "SETTLING"
        case .released: return "RELEASED"
        case .voided: return "VOIDED"
        }
    }

    public var potentiallyBurning: Bool {
        switch self {
        case .reserved, .starting, .active, .unknown, .stopRequested:
            return true
        case .releaseConfirmed, .settling, .released, .voided:
            return false
        }
    }

    public var occupiesLane: Bool {
        !isTerminal
    }

    public var blocksNewAdmission: Bool {
        self == .unknown || self == .stopRequested
    }
}

public enum KillOutcome: String, Codable, Equatable, Sendable {
    case requestNotDelivered = "RequestNotDelivered"
    case stopRequested = "StopRequested"
    case runtimeStatusUnknown = "RuntimeStatusUnknown"
    case releaseConfirmed = "ReleaseConfirmed"
    case settlementPending = "SettlementPending"
    case settled = "Settled"

    public var label: String {
        switch self {
        case .requestNotDelivered: return "Request not delivered"
        case .stopRequested: return "Stop requested"
        case .runtimeStatusUnknown: return "Runtime status unknown"
        case .releaseConfirmed: return "Release confirmed"
        case .settlementPending: return "Settlement pending"
        case .settled: return "Settled"
        }
    }
}

public enum BenchVerdict: String, Codable, Equatable, Sendable {
    case pass = "Pass"
    case fail = "Fail"
}

public struct LeaseView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { leaseId }

    public let leaseId: String
    public let accountId: String
    public let ownerId: String
    public let lane: LaneKind
    public let accelerator: Accelerator
    public let state: LeaseState
    public let rateMaxMcuH: Int64
    public let reservedMcu: Int64
    public let ttlS: UInt64
    public let tailS: UInt64
    public let createdWallS: Int64
    public let releaseConfirmedWallS: Int64?
    public let jobLabel: String

    enum CodingKeys: String, CodingKey {
        case leaseId = "lease_id"
        case accountId = "account_id"
        case ownerId = "owner_id"
        case lane
        case accelerator
        case state
        case rateMaxMcuH = "rate_max_mcu_h"
        case reservedMcu = "reserved_mcu"
        case ttlS = "ttl_s"
        case tailS = "tail_s"
        case createdWallS = "created_wall_s"
        case releaseConfirmedWallS = "release_confirmed_wall_s"
        case jobLabel = "job_label"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        leaseId = try c.decode(String.self, forKey: .leaseId)
        accountId = try c.decodeIfPresent(String.self, forKey: .accountId) ?? "per"
        ownerId = try c.decode(String.self, forKey: .ownerId)
        lane = try c.decode(LaneKind.self, forKey: .lane)
        accelerator = try c.decode(Accelerator.self, forKey: .accelerator)
        state = try c.decode(LeaseState.self, forKey: .state)
        rateMaxMcuH = try c.decode(Int64.self, forKey: .rateMaxMcuH)
        reservedMcu = try c.decode(Int64.self, forKey: .reservedMcu)
        ttlS = try c.decode(UInt64.self, forKey: .ttlS)
        tailS = try c.decode(UInt64.self, forKey: .tailS)
        createdWallS = try c.decode(Int64.self, forKey: .createdWallS)
        releaseConfirmedWallS = try c.decodeIfPresent(Int64.self, forKey: .releaseConfirmedWallS)
        jobLabel = try c.decode(String.self, forKey: .jobLabel)
    }

    public init(
        leaseId: String,
        accountId: String = "per",
        ownerId: String,
        lane: LaneKind,
        accelerator: Accelerator,
        state: LeaseState,
        rateMaxMcuH: Int64,
        reservedMcu: Int64,
        ttlS: UInt64,
        tailS: UInt64,
        createdWallS: Int64,
        releaseConfirmedWallS: Int64?,
        jobLabel: String
    ) {
        self.leaseId = leaseId
        self.accountId = accountId
        self.ownerId = ownerId
        self.lane = lane
        self.accelerator = accelerator
        self.state = state
        self.rateMaxMcuH = rateMaxMcuH
        self.reservedMcu = reservedMcu
        self.ttlS = ttlS
        self.tailS = tailS
        self.createdWallS = createdWallS
        self.releaseConfirmedWallS = releaseConfirmedWallS
        self.jobLabel = jobLabel
    }
}

public struct OwnerBudgetView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { ownerId }

    public let ownerId: String
    public let colabUsedMcu: Int64
    public let colabReservedMcu: Int64?
    public let colabRemainingMcu: Int64?
    public let colabLimitMcu: Int64
    public let gcpUsedUusd: Int64
    public let gcpLimitUusd: Int64
    public let flowVideoUsed: Int64
    public let flowVideoLimit: Int64
    public let flowMusicUsed: Int64
    public let flowMusicLimit: Int64

    enum CodingKeys: String, CodingKey {
        case ownerId = "owner_id"
        case colabUsedMcu = "colab_used_mcu"
        case colabReservedMcu = "colab_reserved_mcu"
        case colabRemainingMcu = "colab_remaining_mcu"
        case colabLimitMcu = "colab_limit_mcu"
        case gcpUsedUusd = "gcp_used_uusd"
        case gcpLimitUusd = "gcp_limit_uusd"
        case flowVideoUsed = "flow_video_used"
        case flowVideoLimit = "flow_video_limit"
        case flowMusicUsed = "flow_music_used"
        case flowMusicLimit = "flow_music_limit"
    }
}

public struct GateRecordView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { gateId }

    public let gateId: String
    public let gateSeq: Int64
    public let status: GateStatus
    public let evidenceSummary: String
    public let detail: String
    public let verifiedWallS: Int64?
    public let ageLabel: String

    enum CodingKeys: String, CodingKey {
        case gateId = "gate_id"
        case gateSeq = "gate_seq"
        case status
        case evidenceSummary = "evidence_summary"
        case detail
        case verifiedWallS = "verified_wall_s"
        case ageLabel = "age_label"
    }

    public init(
        gateId: String,
        gateSeq: Int64,
        status: GateStatus,
        evidenceSummary: String,
        detail: String,
        verifiedWallS: Int64?,
        ageLabel: String
    ) {
        self.gateId = gateId
        self.gateSeq = gateSeq
        self.status = status
        self.evidenceSummary = evidenceSummary
        self.detail = detail
        self.verifiedWallS = verifiedWallS
        self.ageLabel = ageLabel
    }
}

public struct BenchReceiptView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { receiptId }

    public let receiptId: String
    public let modelRev: String
    public let experiment: String
    public let klDivergence: Double
    public let pplDeltaPct: Double
    public let deltaNll: Double
    public let tier4Passed: UInt32
    public let tier4Total: UInt32
    public let verdict: BenchVerdict
    public let createdWallS: Int64

    enum CodingKeys: String, CodingKey {
        case receiptId = "receipt_id"
        case modelRev = "model_rev"
        case experiment
        case klDivergence = "kl_divergence"
        case pplDeltaPct = "ppl_delta_pct"
        case deltaNll = "delta_nll"
        case tier4Passed = "tier4_passed"
        case tier4Total = "tier4_total"
        case verdict
        case createdWallS = "created_wall_s"
    }
}

public struct DoctorCheckView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { checkId }

    public let checkId: String
    public let category: String
    public let ok: Bool
    public let summary: String
    public let detail: String

    enum CodingKeys: String, CodingKey {
        case checkId = "check_id"
        case category
        case ok
        case summary
        case detail
    }
}

public struct DoctorReport: Codable, Equatable, Sendable {
    public let checkedWallS: Int64
    public let allPassed: Bool
    public let macLoopbackOk: Bool
    public let checks: [DoctorCheckView]

    enum CodingKeys: String, CodingKey {
        case checkedWallS = "checked_wall_s"
        case allPassed = "all_passed"
        case macLoopbackOk = "mac_loopback_ok"
        case checks
    }

    public init(
        checkedWallS: Int64,
        allPassed: Bool,
        macLoopbackOk: Bool,
        checks: [DoctorCheckView]
    ) {
        self.checkedWallS = checkedWallS
        self.allPassed = allPassed
        self.macLoopbackOk = macLoopbackOk
        self.checks = checks
    }
}

public struct OutboxItemView: Codable, Equatable, Identifiable, Sendable {
    public var id: Int64 { outboxId }

    public let outboxId: Int64
    public let leaseId: String
    public let effectKind: String
    public let status: String
    public let attempts: Int64
    public let createdWallS: Int64

    enum CodingKeys: String, CodingKey {
        case outboxId = "outbox_id"
        case leaseId = "lease_id"
        case effectKind = "effect_kind"
        case status
        case attempts
        case createdWallS = "created_wall_s"
    }
}

public struct AuditEventView: Codable, Equatable, Identifiable, Sendable {
    public var id: Int64 { eventId }

    public let eventId: Int64
    public let wallS: Int64
    public let summary: String
    public let severity: String

    enum CodingKeys: String, CodingKey {
        case eventId = "event_id"
        case wallS = "wall_s"
        case summary
        case severity
    }
}

public struct SearchHitView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { hitId }

    public let hitId: String
    public let sourceRepo: String
    public let title: String
    public let snippet: String
    public let rrfScore: Double

    enum CodingKeys: String, CodingKey {
        case hitId = "hit_id"
        case sourceRepo = "source_repo"
        case title
        case snippet
        case rrfScore = "rrf_score"
    }
}

public struct SettlementStatusView: Codable, Equatable, Sendable {
    public let label: String
    public let cooldownRemainingS: UInt64?
    public let awaitingBalanceRefresh: Bool

    enum CodingKeys: String, CodingKey {
        case label
        case cooldownRemainingS = "cooldown_remaining_s"
        case awaitingBalanceRefresh = "awaiting_balance_refresh"
    }

    public init(label: String, cooldownRemainingS: UInt64?, awaitingBalanceRefresh: Bool) {
        self.label = label
        self.cooldownRemainingS = cooldownRemainingS
        self.awaitingBalanceRefresh = awaitingBalanceRefresh
    }
}

public struct AllowanceSummaryView: Codable, Equatable, Sendable {
    public let colabBalanceRecorded: Bool
    public let colabAvailableMcu: Int64
    public let colabActiveCapMcu: Int64
    public let colabFloorMcu: Int64
    public let colabDay83Unlocked: Bool
    public let oldestTrancheAgeDays: UInt16
    public let gcpSpentUusd: Int64
    public let gcpActiveCapUusd: Int64
    public let gcpHourlyUusd: Int64
    public let gcpHourlyStopUusd: Int64
    public let flowVideoUsed: Int64
    public let flowVideoCap: Int64
    public let flowMusicUsed: Int64
    public let flowMusicCap: Int64
    public let codingWindowLabel: String
    public let julesDeadlineNote: String?

    enum CodingKeys: String, CodingKey {
        case colabBalanceRecorded = "colab_balance_recorded"
        case colabAvailableMcu = "colab_available_mcu"
        case colabActiveCapMcu = "colab_active_cap_mcu"
        case colabFloorMcu = "colab_floor_mcu"
        case colabDay83Unlocked = "colab_day83_unlocked"
        case oldestTrancheAgeDays = "oldest_tranche_age_days"
        case gcpSpentUusd = "gcp_spent_uusd"
        case gcpActiveCapUusd = "gcp_active_cap_uusd"
        case gcpHourlyUusd = "gcp_hourly_uusd"
        case gcpHourlyStopUusd = "gcp_hourly_stop_uusd"
        case flowVideoUsed = "flow_video_used"
        case flowVideoCap = "flow_video_cap"
        case flowMusicUsed = "flow_music_used"
        case flowMusicCap = "flow_music_cap"
        case codingWindowLabel = "coding_window_label"
        case julesDeadlineNote = "jules_deadline_note"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        colabBalanceRecorded = try c.decodeIfPresent(Bool.self, forKey: .colabBalanceRecorded) ?? false
        colabAvailableMcu = try c.decode(Int64.self, forKey: .colabAvailableMcu)
        colabActiveCapMcu = try c.decode(Int64.self, forKey: .colabActiveCapMcu)
        colabFloorMcu = try c.decode(Int64.self, forKey: .colabFloorMcu)
        colabDay83Unlocked = try c.decode(Bool.self, forKey: .colabDay83Unlocked)
        oldestTrancheAgeDays = try c.decode(UInt16.self, forKey: .oldestTrancheAgeDays)
        gcpSpentUusd = try c.decode(Int64.self, forKey: .gcpSpentUusd)
        gcpActiveCapUusd = try c.decode(Int64.self, forKey: .gcpActiveCapUusd)
        gcpHourlyUusd = try c.decode(Int64.self, forKey: .gcpHourlyUusd)
        gcpHourlyStopUusd = try c.decode(Int64.self, forKey: .gcpHourlyStopUusd)
        flowVideoUsed = try c.decode(Int64.self, forKey: .flowVideoUsed)
        flowVideoCap = try c.decode(Int64.self, forKey: .flowVideoCap)
        flowMusicUsed = try c.decode(Int64.self, forKey: .flowMusicUsed)
        flowMusicCap = try c.decode(Int64.self, forKey: .flowMusicCap)
        codingWindowLabel = try c.decode(String.self, forKey: .codingWindowLabel)
        julesDeadlineNote = try c.decodeIfPresent(String.self, forKey: .julesDeadlineNote)
    }

    public init(
        colabBalanceRecorded: Bool,
        colabAvailableMcu: Int64,
        colabActiveCapMcu: Int64,
        colabFloorMcu: Int64,
        colabDay83Unlocked: Bool,
        oldestTrancheAgeDays: UInt16,
        gcpSpentUusd: Int64,
        gcpActiveCapUusd: Int64,
        gcpHourlyUusd: Int64,
        gcpHourlyStopUusd: Int64,
        flowVideoUsed: Int64,
        flowVideoCap: Int64,
        flowMusicUsed: Int64,
        flowMusicCap: Int64,
        codingWindowLabel: String,
        julesDeadlineNote: String?
    ) {
        self.colabBalanceRecorded = colabBalanceRecorded
        self.colabAvailableMcu = colabAvailableMcu
        self.colabActiveCapMcu = colabActiveCapMcu
        self.colabFloorMcu = colabFloorMcu
        self.colabDay83Unlocked = colabDay83Unlocked
        self.oldestTrancheAgeDays = oldestTrancheAgeDays
        self.gcpSpentUusd = gcpSpentUusd
        self.gcpActiveCapUusd = gcpActiveCapUusd
        self.gcpHourlyUusd = gcpHourlyUusd
        self.gcpHourlyStopUusd = gcpHourlyStopUusd
        self.flowVideoUsed = flowVideoUsed
        self.flowVideoCap = flowVideoCap
        self.flowMusicUsed = flowMusicUsed
        self.flowMusicCap = flowMusicCap
        self.codingWindowLabel = codingWindowLabel
        self.julesDeadlineNote = julesDeadlineNote
    }
}

public struct AgyQuotaBucketView: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let group: String
    public let window: String
    public let remainingPct: UInt8
    public let resetIso: String?

    enum CodingKeys: String, CodingKey {
        case id
        case group
        case window
        case remainingPct = "remaining_pct"
        case resetIso = "reset_iso"
    }

    public init(id: String, group: String, window: String, remainingPct: UInt8, resetIso: String?) {
        self.id = id
        self.group = group
        self.window = window
        self.remainingPct = remainingPct
        self.resetIso = resetIso
    }
}

public struct AgyQuotaView: Codable, Equatable, Sendable {
    public let observedWallS: Int64?
    public let cliVersion: String
    public let ok: Bool
    public let summaryLabel: String
    public let buckets: [AgyQuotaBucketView]
    public let error: String?

    enum CodingKeys: String, CodingKey {
        case observedWallS = "observed_wall_s"
        case cliVersion = "cli_version"
        case ok
        case summaryLabel = "summary_label"
        case buckets
        case error
    }

    public init(
        observedWallS: Int64?,
        cliVersion: String,
        ok: Bool,
        summaryLabel: String,
        buckets: [AgyQuotaBucketView],
        error: String?
    ) {
        self.observedWallS = observedWallS
        self.cliVersion = cliVersion
        self.ok = ok
        self.summaryLabel = summaryLabel
        self.buckets = buckets
        self.error = error
    }
}

public struct GcpServiceSpendView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { "\(serviceName)|\(projectId)" }

    public let serviceName: String
    public let projectId: String
    public let grossUusd: Int64
    public let creditsUusd: Int64

    enum CodingKeys: String, CodingKey {
        case serviceName = "service_name"
        case projectId = "project_id"
        case grossUusd = "gross_uusd"
        case creditsUusd = "credits_uusd"
    }
}

public struct GcpBillingView: Codable, Equatable, Sendable {
    public let observedWallS: Int64?
    public let invoiceMonth: String
    public let latestExportTime: String?
    public let grossUusd: Int64
    public let creditsUusd: Int64
    public let netUusd: Int64
    public let hourlyGrossUusd: Int64
    public let sourceLabel: String
    public let topServices: [GcpServiceSpendView]
    public let error: String?

    enum CodingKeys: String, CodingKey {
        case observedWallS = "observed_wall_s"
        case invoiceMonth = "invoice_month"
        case latestExportTime = "latest_export_time"
        case grossUusd = "gross_uusd"
        case creditsUusd = "credits_uusd"
        case netUusd = "net_uusd"
        case hourlyGrossUusd = "hourly_gross_uusd"
        case sourceLabel = "source_label"
        case topServices = "top_services"
        case error
    }
}

public struct LiveServiceProbeView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { serviceId }

    public let serviceId: String
    public let label: String
    public let endpoint: String
    public let ok: Bool
    public let statusText: String
    public let detail: String
    public let latencyMs: UInt32?
    public let checkedWallS: Int64

    enum CodingKeys: String, CodingKey {
        case serviceId = "service_id"
        case label
        case endpoint
        case ok
        case statusText = "status_text"
        case detail
        case latencyMs = "latency_ms"
        case checkedWallS = "checked_wall_s"
    }
}

public struct ColabApiStatusView: Codable, Equatable, Sendable {
    public let projectId: String
    public let colaboratoryEnabled: Bool
    public let notebookEnabled: Bool
    public let billingBudgetsEnabled: Bool
    public let colabCliInstalled: Bool
    public let checkedWallS: Int64?
    public let summary: String
    public let monitor: ColabMonitor?
    public let liveRateMcuH: Int64?
    public let activeAssignments: UInt32?

    enum CodingKeys: String, CodingKey {
        case projectId = "project_id"
        case colaboratoryEnabled = "colaboratory_enabled"
        case notebookEnabled = "notebook_enabled"
        case billingBudgetsEnabled = "billing_budgets_enabled"
        case colabCliInstalled = "colab_cli_installed"
        case checkedWallS = "checked_wall_s"
        case summary
        case monitor
        case liveRateMcuH = "live_rate_mcu_h"
        case activeAssignments = "active_assignments"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        projectId = try c.decode(String.self, forKey: .projectId)
        colaboratoryEnabled = try c.decode(Bool.self, forKey: .colaboratoryEnabled)
        notebookEnabled = try c.decode(Bool.self, forKey: .notebookEnabled)
        billingBudgetsEnabled = try c.decode(Bool.self, forKey: .billingBudgetsEnabled)
        colabCliInstalled = try c.decode(Bool.self, forKey: .colabCliInstalled)
        checkedWallS = try c.decodeIfPresent(Int64.self, forKey: .checkedWallS)
        summary = try c.decode(String.self, forKey: .summary)
        monitor = try c.decodeIfPresent(ColabMonitor.self, forKey: .monitor)
        liveRateMcuH = try c.decodeIfPresent(Int64.self, forKey: .liveRateMcuH)
        activeAssignments = try c.decodeIfPresent(UInt32.self, forKey: .activeAssignments)
    }

    public init(
        projectId: String = "",
        colaboratoryEnabled: Bool = false,
        notebookEnabled: Bool = false,
        billingBudgetsEnabled: Bool = false,
        colabCliInstalled: Bool = false,
        checkedWallS: Int64? = nil,
        summary: String = "",
        monitor: ColabMonitor? = nil,
        liveRateMcuH: Int64? = nil,
        activeAssignments: UInt32? = nil
    ) {
        self.projectId = projectId
        self.colaboratoryEnabled = colaboratoryEnabled
        self.notebookEnabled = notebookEnabled
        self.billingBudgetsEnabled = billingBudgetsEnabled
        self.colabCliInstalled = colabCliInstalled
        self.checkedWallS = checkedWallS
        self.summary = summary
        self.monitor = monitor
        self.liveRateMcuH = liveRateMcuH
        self.activeAssignments = activeAssignments
    }
}

public struct AccountProfileView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { profileId }

    public let profileId: String
    public let alias: String
    public let shortCode: String
    public let displayOrder: UInt32
    public let enabled: Bool
    public let colabAuth: String
    public let keychainService: String
    public let keychainAccount: String
    public let gcpProjectId: String?
    public let bqBillingTable: String?
    public let gcloudConfig: String?
    public let adcCredentialsPath: String?
    public let verifiedSubjectId: String?

    enum CodingKeys: String, CodingKey {
        case profileId = "profile_id"
        case alias
        case shortCode = "short_code"
        case displayOrder = "display_order"
        case enabled
        case colabAuth = "colab_auth"
        case keychainService = "keychain_service"
        case keychainAccount = "keychain_account"
        case gcpProjectId = "gcp_project_id"
        case bqBillingTable = "bq_billing_table"
        case gcloudConfig = "gcloud_config"
        case adcCredentialsPath = "adc_credentials_path"
        case verifiedSubjectId = "verified_subject_id"
    }

    public init(
        profileId: String,
        alias: String,
        shortCode: String,
        displayOrder: UInt32,
        enabled: Bool = true,
        colabAuth: String = "oauth",
        keychainService: String = "ultra-cockpit.colab",
        keychainAccount: String = "per",
        gcpProjectId: String? = nil,
        bqBillingTable: String? = nil,
        gcloudConfig: String? = nil,
        adcCredentialsPath: String? = nil,
        verifiedSubjectId: String? = nil
    ) {
        self.profileId = profileId
        self.alias = alias
        self.shortCode = shortCode
        self.displayOrder = displayOrder
        self.enabled = enabled
        self.colabAuth = colabAuth
        self.keychainService = keychainService
        self.keychainAccount = keychainAccount
        self.gcpProjectId = gcpProjectId
        self.bqBillingTable = bqBillingTable
        self.gcloudConfig = gcloudConfig
        self.adcCredentialsPath = adcCredentialsPath
        self.verifiedSubjectId = verifiedSubjectId
    }
}

public struct AccountAgyStatusView: Codable, Equatable, Sendable {
    public let isActiveCliAccount: Bool
    public let observedWallS: Int64?
    public let quota: AgyQuotaView?

    enum CodingKeys: String, CodingKey {
        case isActiveCliAccount = "is_active_cli_account"
        case observedWallS = "observed_wall_s"
        case quota
    }

    public init(
        isActiveCliAccount: Bool,
        observedWallS: Int64?,
        quota: AgyQuotaView?
    ) {
        self.isActiveCliAccount = isActiveCliAccount
        self.observedWallS = observedWallS
        self.quota = quota
    }
}

public struct AccountSnapshotView: Codable, Equatable, Identifiable, Sendable {
    public var id: String { profile.profileId }

    public let profile: AccountProfileView
    public let duplicateOfProfileId: String?
    public let colabBalanceRecorded: Bool
    public let colabAvailableMcu: Int64
    public let colabFloorMcu: Int64
    public let combinedRateMcuH: Int64
    public let maxCombinedRateMcuH: Int64
    public let activeLeaseCount: UInt32
    public let reconciliationPending: Bool
    public let gcpSpentUusd: Int64
    public let gcpActiveCapUusd: Int64
    public let gcpHourlyUusd: Int64
    public let flowVideoCap: Int64
    public let flowMusicCap: Int64
    public let g1Passed: Bool
    public let g11Passed: Bool
    public let monitor: ColabMonitor?
    public let gcpBilling: GcpBillingView?
    public let colabApi: ColabApiStatusView?
    public let agy: AccountAgyStatusView?

    enum CodingKeys: String, CodingKey {
        case profile
        case duplicateOfProfileId = "duplicate_of_profile_id"
        case colabBalanceRecorded = "colab_balance_recorded"
        case colabAvailableMcu = "colab_available_mcu"
        case colabFloorMcu = "colab_floor_mcu"
        case combinedRateMcuH = "combined_rate_mcu_h"
        case maxCombinedRateMcuH = "max_combined_rate_mcu_h"
        case activeLeaseCount = "active_lease_count"
        case reconciliationPending = "reconciliation_pending"
        case gcpSpentUusd = "gcp_spent_uusd"
        case gcpActiveCapUusd = "gcp_active_cap_uusd"
        case gcpHourlyUusd = "gcp_hourly_uusd"
        case flowVideoCap = "flow_video_cap"
        case flowMusicCap = "flow_music_cap"
        case g1Passed = "g1_passed"
        case g11Passed = "g11_passed"
        case monitor
        case gcpBilling = "gcp_billing"
        case colabApi = "colab_api"
        case agy
    }

    public init(
        profile: AccountProfileView,
        duplicateOfProfileId: String? = nil,
        colabBalanceRecorded: Bool = false,
        colabAvailableMcu: Int64 = 0,
        colabFloorMcu: Int64 = 80_000,
        combinedRateMcuH: Int64 = 0,
        maxCombinedRateMcuH: Int64 = 18_000,
        activeLeaseCount: UInt32 = 0,
        reconciliationPending: Bool = false,
        gcpSpentUusd: Int64 = 0,
        gcpActiveCapUusd: Int64 = 36_000_000,
        gcpHourlyUusd: Int64 = 0,
        flowVideoCap: Int64 = 9_500,
        flowMusicCap: Int64 = 29_000,
        g1Passed: Bool = false,
        g11Passed: Bool = false,
        monitor: ColabMonitor? = nil,
        gcpBilling: GcpBillingView? = nil,
        colabApi: ColabApiStatusView? = nil,
        agy: AccountAgyStatusView? = nil
    ) {
        self.profile = profile
        self.duplicateOfProfileId = duplicateOfProfileId
        self.colabBalanceRecorded = colabBalanceRecorded
        self.colabAvailableMcu = colabAvailableMcu
        self.colabFloorMcu = colabFloorMcu
        self.combinedRateMcuH = combinedRateMcuH
        self.maxCombinedRateMcuH = maxCombinedRateMcuH
        self.activeLeaseCount = activeLeaseCount
        self.reconciliationPending = reconciliationPending
        self.gcpSpentUusd = gcpSpentUusd
        self.gcpActiveCapUusd = gcpActiveCapUusd
        self.gcpHourlyUusd = gcpHourlyUusd
        self.flowVideoCap = flowVideoCap
        self.flowMusicCap = flowMusicCap
        self.g1Passed = g1Passed
        self.g11Passed = g11Passed
        self.monitor = monitor
        self.gcpBilling = gcpBilling
        self.colabApi = colabApi
        self.agy = agy
    }
}

public struct CockpitSnapshot: Codable, Equatable, Sendable {
    public let protocolVersion: UInt32
    public let snapshotSeq: UInt64
    public let capturedWallS: Int64
    public let ledgerAgeS: UInt64
    public let daemonConnected: Bool
    public let reconciliationPending: Bool
    public let admissionState: AdmissionBannerState
    public let admissionReason: String
    public let macBindingStatus: String
    public let colabSocketEvidence: SocketEvidenceState
    public let colabSocketDetail: String
    public let activeLeases: [LeaseView]
    public let combinedRateMcuH: Int64
    public let maxCombinedRateMcuH: Int64
    public let outboxPending: [OutboxItemView]
    public let settlement: SettlementStatusView
    public let allowances: AllowanceSummaryView
    public let owners: [OwnerBudgetView]
    public let gates: [GateRecordView]
    public let benchReceipts: [BenchReceiptView]
    public let doctor: DoctorReport
    public let recentEvents: [AuditEventView]
    public let searchResults: [SearchHitView]
    public let searchQuery: String
    public let diagnosticsLatencyMsTenths: UInt32
    public let agyQuota: AgyQuotaView?
    public let gcpBilling: GcpBillingView?
    public let localServices: [LiveServiceProbeView]
    public let colabApi: ColabApiStatusView?
    public let accounts: [AccountSnapshotView]
    // Release 2.0 (IPC v4) views. A v3 daemon does not send them.
    /// Every lease that is not terminal.
    public let runtimeLeases: [RuntimeLeaseV4View]
    public let stopTimelines: [StopTimelineView]
    public let settlements: [SettlementRecordView]
    public let ownerMonthlyUsage: [OwnerMonthlyUsageView]
    public let hardwareCatalog: [HardwareCatalogItemView]
    public let pendingApprovals: [ApprovalSummaryView]
    /// A stop that the daemon cannot confirm, or an account that it cannot read.
    public let stopWorkerAlert: String?

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol_version"
        case snapshotSeq = "snapshot_seq"
        case capturedWallS = "captured_wall_s"
        case ledgerAgeS = "ledger_age_s"
        case daemonConnected = "daemon_connected"
        case reconciliationPending = "reconciliation_pending"
        case admissionState = "admission_state"
        case admissionReason = "admission_reason"
        case macBindingStatus = "mac_binding_status"
        case colabSocketEvidence = "colab_socket_evidence"
        case colabSocketDetail = "colab_socket_detail"
        case activeLeases = "active_leases"
        case combinedRateMcuH = "combined_rate_mcu_h"
        case maxCombinedRateMcuH = "max_combined_rate_mcu_h"
        case outboxPending = "outbox_pending"
        case settlement
        case allowances
        case owners
        case gates
        case benchReceipts = "bench_receipts"
        case doctor
        case recentEvents = "recent_events"
        case searchResults = "search_results"
        case searchQuery = "search_query"
        case diagnosticsLatencyMsTenths = "diagnostics_latency_ms_tenths"
        case agyQuota = "agy_quota"
        case gcpBilling = "gcp_billing"
        case localServices = "local_services"
        case colabApi = "colab_api"
        case accounts
        case runtimeLeases = "runtime_leases"
        case stopTimelines = "stop_timelines"
        case settlements
        case ownerMonthlyUsage = "owner_monthly_usage"
        case hardwareCatalog = "hardware_catalog"
        case pendingApprovals = "pending_approvals"
        case stopWorkerAlert = "stop_worker_alert"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        protocolVersion = try c.decode(UInt32.self, forKey: .protocolVersion)
        snapshotSeq = try c.decode(UInt64.self, forKey: .snapshotSeq)
        capturedWallS = try c.decode(Int64.self, forKey: .capturedWallS)
        ledgerAgeS = try c.decode(UInt64.self, forKey: .ledgerAgeS)
        daemonConnected = try c.decode(Bool.self, forKey: .daemonConnected)
        reconciliationPending = try c.decode(Bool.self, forKey: .reconciliationPending)
        admissionState = try c.decode(AdmissionBannerState.self, forKey: .admissionState)
        admissionReason = try c.decode(String.self, forKey: .admissionReason)
        macBindingStatus = try c.decode(String.self, forKey: .macBindingStatus)
        colabSocketEvidence = try c.decode(SocketEvidenceState.self, forKey: .colabSocketEvidence)
        colabSocketDetail = try c.decode(String.self, forKey: .colabSocketDetail)
        activeLeases = try c.decode([LeaseView].self, forKey: .activeLeases)
        combinedRateMcuH = try c.decode(Int64.self, forKey: .combinedRateMcuH)
        maxCombinedRateMcuH = try c.decode(Int64.self, forKey: .maxCombinedRateMcuH)
        outboxPending = try c.decode([OutboxItemView].self, forKey: .outboxPending)
        settlement = try c.decode(SettlementStatusView.self, forKey: .settlement)
        allowances = try c.decode(AllowanceSummaryView.self, forKey: .allowances)
        owners = try c.decode([OwnerBudgetView].self, forKey: .owners)
        gates = try c.decode([GateRecordView].self, forKey: .gates)
        benchReceipts = try c.decode([BenchReceiptView].self, forKey: .benchReceipts)
        doctor = try c.decode(DoctorReport.self, forKey: .doctor)
        recentEvents = try c.decode([AuditEventView].self, forKey: .recentEvents)
        searchResults = try c.decodeIfPresent([SearchHitView].self, forKey: .searchResults) ?? []
        searchQuery = try c.decodeIfPresent(String.self, forKey: .searchQuery) ?? ""
        diagnosticsLatencyMsTenths = try c.decode(UInt32.self, forKey: .diagnosticsLatencyMsTenths)
        agyQuota = try c.decodeIfPresent(AgyQuotaView.self, forKey: .agyQuota)
        gcpBilling = try c.decodeIfPresent(GcpBillingView.self, forKey: .gcpBilling)
        localServices = try c.decodeIfPresent([LiveServiceProbeView].self, forKey: .localServices) ?? []
        colabApi = try c.decodeIfPresent(ColabApiStatusView.self, forKey: .colabApi)
        accounts = try c.decodeIfPresent([AccountSnapshotView].self, forKey: .accounts) ?? []
        runtimeLeases = try c.decodeIfPresent([RuntimeLeaseV4View].self, forKey: .runtimeLeases) ?? []
        stopTimelines = try c.decodeIfPresent([StopTimelineView].self, forKey: .stopTimelines) ?? []
        settlements = try c.decodeIfPresent([SettlementRecordView].self, forKey: .settlements) ?? []
        ownerMonthlyUsage = try c.decodeIfPresent([OwnerMonthlyUsageView].self, forKey: .ownerMonthlyUsage) ?? []
        hardwareCatalog = try c.decodeIfPresent([HardwareCatalogItemView].self, forKey: .hardwareCatalog) ?? []
        pendingApprovals = try c.decodeIfPresent([ApprovalSummaryView].self, forKey: .pendingApprovals) ?? []
        stopWorkerAlert = try c.decodeIfPresent(String.self, forKey: .stopWorkerAlert)
    }

    public init(
        protocolVersion: UInt32 = 3,
        snapshotSeq: UInt64,
        capturedWallS: Int64,
        ledgerAgeS: UInt64,
        daemonConnected: Bool,
        reconciliationPending: Bool,
        admissionState: AdmissionBannerState,
        admissionReason: String,
        macBindingStatus: String,
        colabSocketEvidence: SocketEvidenceState,
        colabSocketDetail: String,
        activeLeases: [LeaseView],
        combinedRateMcuH: Int64,
        maxCombinedRateMcuH: Int64,
        outboxPending: [OutboxItemView],
        settlement: SettlementStatusView,
        allowances: AllowanceSummaryView,
        owners: [OwnerBudgetView],
        gates: [GateRecordView],
        benchReceipts: [BenchReceiptView],
        doctor: DoctorReport,
        recentEvents: [AuditEventView],
        searchResults: [SearchHitView] = [],
        searchQuery: String = "",
        diagnosticsLatencyMsTenths: UInt32 = 1,
        agyQuota: AgyQuotaView? = nil,
        gcpBilling: GcpBillingView? = nil,
        localServices: [LiveServiceProbeView] = [],
        colabApi: ColabApiStatusView? = nil,
        accounts: [AccountSnapshotView] = [],
        runtimeLeases: [RuntimeLeaseV4View] = [],
        stopTimelines: [StopTimelineView] = [],
        settlements: [SettlementRecordView] = [],
        ownerMonthlyUsage: [OwnerMonthlyUsageView] = [],
        hardwareCatalog: [HardwareCatalogItemView] = [],
        pendingApprovals: [ApprovalSummaryView] = [],
        stopWorkerAlert: String? = nil
    ) {
        self.protocolVersion = protocolVersion
        self.snapshotSeq = snapshotSeq
        self.capturedWallS = capturedWallS
        self.ledgerAgeS = ledgerAgeS
        self.daemonConnected = daemonConnected
        self.reconciliationPending = reconciliationPending
        self.admissionState = admissionState
        self.admissionReason = admissionReason
        self.macBindingStatus = macBindingStatus
        self.colabSocketEvidence = colabSocketEvidence
        self.colabSocketDetail = colabSocketDetail
        self.activeLeases = activeLeases
        self.combinedRateMcuH = combinedRateMcuH
        self.maxCombinedRateMcuH = maxCombinedRateMcuH
        self.outboxPending = outboxPending
        self.settlement = settlement
        self.allowances = allowances
        self.owners = owners
        self.gates = gates
        self.benchReceipts = benchReceipts
        self.doctor = doctor
        self.recentEvents = recentEvents
        self.searchResults = searchResults
        self.searchQuery = searchQuery
        self.diagnosticsLatencyMsTenths = diagnosticsLatencyMsTenths
        self.agyQuota = agyQuota
        self.gcpBilling = gcpBilling
        self.localServices = localServices
        self.colabApi = colabApi
        self.accounts = accounts
        self.runtimeLeases = runtimeLeases
        self.stopTimelines = stopTimelines
        self.settlements = settlements
        self.ownerMonthlyUsage = ownerMonthlyUsage
        self.hardwareCatalog = hardwareCatalog
        self.pendingApprovals = pendingApprovals
        self.stopWorkerAlert = stopWorkerAlert
    }
}

// MARK: - Calibration C1

/// The bounds of the one calibration that this build can approve. The daemon enforces them.
public enum CanonicalCalibrationDiagnostic {
    /// SHA-256 of `crates/ultra-provider/src/c1_diagnostic.py`. A test compares them.
    public static let sha256 = "d474e485e0e863eaed686ecc2a9cbf6844f995fbc00273ad33f45c9c30c5a907"
    public static let maxTtlS: UInt64 = 1_200
    public static let maxReservationMcu: Int64 = 33_000
    public static let defaultHardwareKey = "VARIANT_GPU/L4/SHAPE_STANDARD"
}

/// The bounds of the pinned G2 SIGSTOP/SIGTERM signal probe. The daemon enforces them.
public enum CanonicalG2SignalProbe {
    /// SHA-256 of `crates/ultra-provider/src/g2_signal_probe.py`. A test compares them.
    public static let sha256 = "214be07a908e21409625fc2b2d93270c3336ef61330a72b59db2cc952c089323"
    public static let maxTtlS: UInt64 = 600
    public static let maxReservationMcu: Int64 = 30_000
    public static let defaultHardwareKey = "VARIANT_GPU/L4/SHAPE_STANDARD"
}

/// Defaults for the zero-attach G3 unattended idle-cutoff soak (`opt-3a` + `opt-4b`).
public enum CanonicalG3IdleProbe {
    public static let jobLabel = "g3-idle-cutoff-probe"
    public static let defaultTtlS: UInt64 = 7_200
    public static let defaultHardwareKey = "VARIANT_GPU/L4/SHAPE_STANDARD"
    public static let workload: WorkloadProfile = .interactiveCompute
    public static let sleepPolicy: SleepPolicy = .stopOnSleep
}

// MARK: - IPC Protocol v3

public enum IpcRequest: Sendable, Equatable {
    case ping
    case getSnapshot
    case subscribe(sinceSeq: UInt64)
    case syncTelemetry
    case syncTelemetryWait
    case refreshColab
    case refreshColabAccount(profileId: String)
    case setActiveAgyAccount(profileId: String)
    case runDoctor
    case runLocalProbes
    case triggerReconcile
    case stopTargets(leaseIds: [String], reason: String)
    case requestStop(leaseId: String?, reason: String)
    case confirmRelease(leaseId: String, confirmedWallS: Int64)
    case finalizeSettlement(leaseId: String)
    case clearReconciliation(note: String)
    case recordBalanceRefresh(
        accountId: String? = nil,
        balanceMcu: Int64,
        observedWallS: Int64,
        oldestTrancheAgeDays: UInt16
    )
}

extension IpcRequest: Encodable {
    private enum VariantKey: String, CodingKey {
        case Subscribe
        case RefreshColabAccount
        case SetActiveAgyAccount
        case StopTargets
        case RequestStop
        case ConfirmRelease
        case FinalizeSettlement
        case ClearReconciliation
        case RecordBalanceRefresh
    }

    private struct SubscribeBody: Encodable {
        let since_seq: UInt64
    }

    private struct ProfileIdBody: Encodable {
        let profile_id: String
    }

    private struct StopTargetsBody: Encodable {
        let lease_ids: [String]
        let reason: String
    }

    private struct RequestStopBody: Encodable {
        let lease_id: String?
        let reason: String
    }

    private struct ConfirmReleaseBody: Encodable {
        let lease_id: String
        let confirmed_wall_s: Int64
    }

    private struct FinalizeSettlementBody: Encodable {
        let lease_id: String
    }

    private struct ClearReconciliationBody: Encodable {
        let note: String
    }

    private struct RecordBalanceRefreshBody: Encodable {
        let account_id: String?
        let balance_mcu: Int64
        let observed_wall_s: Int64
        let oldest_tranche_age_days: UInt16
    }

    public func encode(to encoder: Encoder) throws {
        switch self {
        case .ping:
            var c = encoder.singleValueContainer()
            try c.encode("Ping")
        case .getSnapshot:
            var c = encoder.singleValueContainer()
            try c.encode("GetSnapshot")
        case .syncTelemetry:
            var c = encoder.singleValueContainer()
            try c.encode("SyncTelemetry")
        case .refreshColab:
            var c = encoder.singleValueContainer()
            try c.encode("RefreshColab")
        case .refreshColabAccount(let profileId):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(ProfileIdBody(profile_id: profileId), forKey: .RefreshColabAccount)
        case .setActiveAgyAccount(let profileId):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(ProfileIdBody(profile_id: profileId), forKey: .SetActiveAgyAccount)
        case .syncTelemetryWait:
            var c = encoder.singleValueContainer()
            try c.encode("SyncTelemetryWait")
        case .runDoctor:
            var c = encoder.singleValueContainer()
            try c.encode("RunDoctor")
        case .runLocalProbes:
            var c = encoder.singleValueContainer()
            try c.encode("RunLocalProbes")
        case .triggerReconcile:
            var c = encoder.singleValueContainer()
            try c.encode("TriggerReconcile")
        case .subscribe(let sinceSeq):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(SubscribeBody(since_seq: sinceSeq), forKey: .Subscribe)
        case .stopTargets(let leaseIds, let reason):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(StopTargetsBody(lease_ids: leaseIds, reason: reason), forKey: .StopTargets)
        case .requestStop(let leaseId, let reason):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(RequestStopBody(lease_id: leaseId, reason: reason), forKey: .RequestStop)
        case .confirmRelease(let leaseId, let confirmedWallS):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(
                ConfirmReleaseBody(lease_id: leaseId, confirmed_wall_s: confirmedWallS),
                forKey: .ConfirmRelease
            )
        case .finalizeSettlement(let leaseId):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(FinalizeSettlementBody(lease_id: leaseId), forKey: .FinalizeSettlement)
        case .clearReconciliation(let note):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(ClearReconciliationBody(note: note), forKey: .ClearReconciliation)
        case .recordBalanceRefresh(let accountId, let balanceMcu, let observedWallS, let oldestTrancheAgeDays):
            var c = encoder.container(keyedBy: VariantKey.self)
            try c.encode(
                RecordBalanceRefreshBody(
                    account_id: accountId,
                    balance_mcu: balanceMcu,
                    observed_wall_s: observedWallS,
                    oldest_tranche_age_days: oldestTrancheAgeDays
                ),
                forKey: .RecordBalanceRefresh
            )
        }
    }
}

public struct IpcEnvelope: Encodable, Sendable {
    public let protocolVersion: UInt32
    public let idempotencyKey: String
    public let caller: String
    public let request: IpcRequest

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol_version"
        case idempotencyKey = "idempotency_key"
        case caller
        case request
    }

    public init(
        protocolVersion: UInt32 = 3,
        idempotencyKey: String = "menubar-\(UUID().uuidString.lowercased())",
        caller: String = "ultra-menubar",
        request: IpcRequest
    ) {
        self.protocolVersion = protocolVersion
        self.idempotencyKey = idempotencyKey
        self.caller = caller
        self.request = request
    }
}

public enum IpcPayload: Decodable, Equatable, Sendable {
    case pong(daemonPid: UInt32, ledgerVersion: Int64)
    case snapshot(CockpitSnapshot)
    case stopAccepted(outcome: KillOutcome, affectedLeaseIds: [String], outboxIds: [Int64])
    case ack(message: String)
    case error(code: String, message: String)
    case searchResults([SearchHitView])
    case leaseAdmitted(leaseId: String)
    case leaseRejected
    case unknown(String)

    private enum VariantKey: String, CodingKey {
        case Pong
        case Snapshot
        case StopAccepted
        case Ack
        case Error
        case SearchResults
        case LeaseAdmitted
        case LeaseRejected
    }

    private struct PongBody: Decodable {
        let daemon_pid: UInt32
        let ledger_version: Int64
    }

    private struct StopAcceptedBody: Decodable {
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

    private struct LeaseAdmittedBody: Decodable {
        let lease_id: String
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: VariantKey.self)
        if let body = try c.decodeIfPresent(PongBody.self, forKey: .Pong) {
            self = .pong(daemonPid: body.daemon_pid, ledgerVersion: body.ledger_version)
        } else if let snap = try c.decodeIfPresent(CockpitSnapshot.self, forKey: .Snapshot) {
            self = .snapshot(snap)
        } else if let body = try c.decodeIfPresent(StopAcceptedBody.self, forKey: .StopAccepted) {
            self = .stopAccepted(
                outcome: body.outcome,
                affectedLeaseIds: body.affected_lease_ids,
                outboxIds: body.outbox_ids
            )
        } else if let body = try c.decodeIfPresent(AckBody.self, forKey: .Ack) {
            self = .ack(message: body.message)
        } else if let body = try c.decodeIfPresent(ErrorBody.self, forKey: .Error) {
            self = .error(code: body.code, message: body.message)
        } else if let hits = try c.decodeIfPresent([SearchHitView].self, forKey: .SearchResults) {
            self = .searchResults(hits)
        } else if let body = try c.decodeIfPresent(LeaseAdmittedBody.self, forKey: .LeaseAdmitted) {
            self = .leaseAdmitted(leaseId: body.lease_id)
        } else if c.contains(.LeaseRejected) {
            self = .leaseRejected
        } else {
            self = .unknown(c.allKeys.first?.rawValue ?? "unknown")
        }
    }
}

public struct IpcResponse: Decodable, Equatable, Sendable {
    public let protocolVersion: UInt32
    public let ok: Bool
    public let idempotencyKey: String
    public let payload: IpcPayload

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol_version"
        case ok
        case idempotencyKey = "idempotency_key"
        case payload
    }
}

// MARK: - HUD Tabs & Shared Formatting

public enum HudTab: String, CaseIterable, Sendable {
    case overview
    case services
    case gates

    public var label: String {
        switch self {
        case .overview: return "Usage"
        case .services: return "Services"
        case .gates: return "Checks"
        }
    }
}

public struct GatePlainInfo: Equatable, Sendable {
    public let title: String
    public let purpose: String
    public let isMacLocal: Bool

    public init(title: String, purpose: String, isMacLocal: Bool) {
        self.title = title
        self.purpose = purpose
        self.isMacLocal = isMacLocal
    }
}

public enum CockpitFormatters {
    private static let shortMonths = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun",
        "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    private static func pad2(_ v: Int64) -> String {
        v < 10 ? "0\(v)" : "\(v)"
    }

    private static func pad3(_ v: Int64) -> String {
        if v < 10 { return "00\(v)" }
        if v < 100 { return "0\(v)" }
        return "\(v)"
    }

    public static func cuWholeOrTenth(_ mcu: Int64) -> String {
        let sign = mcu < 0 ? "-" : ""
        let absVal = mcu < 0 ? (mcu == Int64.min ? Int64.max : -mcu) : mcu
        if absVal >= 100_000 {
            let rounded = (absVal + 500) / 1_000
            return "\(sign)\(rounded)"
        }
        if absVal % 1_000 == 0 {
            return "\(sign)\(absVal / 1_000)"
        }
        let tenths = (absVal + 50) / 100
        return "\(sign)\(tenths / 10).\(tenths % 10)"
    }

    /// Compact split formatter for the menu bar (Decisions 1B + 6A):
    /// `1_400_000` -> `"1.4k"`, `1_000_000` -> `"1.0k"`, `750_000` -> `"750"`, `84_500` -> `"84.5"`.
    public static func cuCompactSplit(_ mcu: Int64) -> String {
        let sign = mcu < 0 ? "-" : ""
        let absVal = mcu < 0 ? (mcu == Int64.min ? Int64.max : -mcu) : mcu
        if absVal >= 999_500 {
            let tenthsK = (absVal + 50_000) / 100_000
            if tenthsK >= 100 {
                return "\(sign)\(tenthsK / 10)k"
            }
            return "\(sign)\(tenthsK / 10).\(tenthsK % 10)k"
        }
        return cuWholeOrTenth(mcu)
    }

    public static func cuShort(_ mcu: Int64) -> String {
        let sign = mcu < 0 ? "-" : ""
        let absVal = abs(mcu)
        return "\(sign)\(absVal / 1_000).\((absVal % 1_000) / 100)"
    }

    /// Three decimals of a rate, so that the rows of the HUD add up to its headline.
    /// The menu bar keeps the short form of `cuRate`.
    public static func cuRateExact(_ mcuH: Int64) -> String {
        let sign = mcuH < 0 ? "-" : ""
        let magnitude = mcuH.magnitude
        return sign + "\(magnitude / 1_000)." + String(format: "%03llu", magnitude % 1_000) + " CU/h"
    }

    public static func cuRate(_ mcuH: Int64) -> String {
        let sign = mcuH < 0 ? "-" : ""
        let absVal = mcuH < 0 ? (mcuH == Int64.min ? Int64.max : -mcuH) : mcuH
        if absVal >= 100_000 {
            let rounded = (absVal + 500) / 1_000
            return "\(sign)\(rounded) CU/h"
        }
        let tenths = (absVal + 50) / 100
        return "\(sign)\(tenths / 10).\(tenths % 10) CU/h"
    }

    public static func usd(_ uusd: Int64) -> String {
        let absVal = uusd < 0 ? (uusd == Int64.min ? Int64.max : -uusd) : uusd
        let dollars = absVal / 1_000_000
        let rem = absVal % 1_000_000
        if rem % 10_000 == 0 {
            let sign = (uusd < 0 && absVal > 0) ? "-" : ""
            return "\(sign)$\(dollars).\(pad2(rem / 10_000))"
        } else if rem % 1_000 == 0 {
            let sign = (uusd < 0 && absVal > 0) ? "-" : ""
            return "\(sign)$\(dollars).\(pad3(rem / 1_000))"
        } else {
            let totalCents = (absVal + 5_000) / 10_000
            let roundedDollars = totalCents / 100
            let roundedCents = totalCents % 100
            let sign = (uusd < 0 && totalCents > 0) ? "-" : ""
            return "\(sign)$\(roundedDollars).\(pad2(roundedCents))"
        }
    }

    public static func usdCompact(_ uusd: Int64) -> String {
        let absVal = uusd < 0 ? (uusd == Int64.min ? Int64.max : -uusd) : uusd
        let totalCents = (absVal + 5_000) / 10_000
        let sign = (uusd < 0 && totalCents > 0) ? "-" : ""
        return "\(sign)$\(totalCents / 100).\(pad2(totalCents % 100))"
    }

    public static func agyBucketShortLabel(group: String, window: String) -> String {
        let gLower = group.lowercased()
        let shortGroup: String
        if gLower.contains("gemini") {
            shortGroup = "Gemini"
        } else if gLower.contains("claude") || gLower.contains("gpt") || gLower.contains("3p") {
            shortGroup = "Claude/GPT"
        } else {
            shortGroup = group.trimmingCharacters(in: .whitespacesAndNewlines)
        }

        let wLower = window.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let shortWin: String
        if wLower == "weekly" || wLower == "7d" {
            shortWin = "7d"
        } else if wLower == "5h" {
            shortWin = "5h"
        } else {
            shortWin = window.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return "\(shortGroup) \(shortWin)"
    }

    public static func agyBucketDisplayLabel(group: String, window: String) -> String {
        let gLower = group.lowercased()
        let wLower = window.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let isWeekly = (wLower == "weekly" || wLower == "7d")
        let isFiveHour = (wLower == "5h")

        if gLower.contains("gemini") {
            if isWeekly { return "Gemini Weekly" }
            if isFiveHour { return "Gemini 5h burst" }
        } else if gLower.contains("claude") || gLower.contains("gpt") || gLower.contains("3p") {
            if isWeekly { return "Claude/GPT 7d" }
            if isFiveHour { return "Claude/GPT 5h" }
        }
        return agyBucketShortLabel(group: group, window: window)
    }

    public static func agyBucketSortOrder(_ bucket: AgyQuotaBucketView) -> Int {
        switch agyBucketShortLabel(group: bucket.group, window: bucket.window) {
        case "Gemini 7d": return 0
        case "Gemini 5h": return 1
        case "Claude/GPT 7d": return 2
        case "Claude/GPT 5h": return 3
        default: return 10
        }
    }

    public static func parseUtcWallSeconds(_ iso: String) -> Int64? {
        let trimmed = iso.trimmingCharacters(in: .whitespacesAndNewlines)
        let bytes = Array(trimmed.utf8)
        guard bytes.count >= 19 else { return nil }
        guard bytes[4] == UInt8(ascii: "-"),
              bytes[7] == UInt8(ascii: "-"),
              (bytes[10] == UInt8(ascii: "T") || bytes[10] == UInt8(ascii: "t") || bytes[10] == UInt8(ascii: " ")),
              bytes[13] == UInt8(ascii: ":"),
              bytes[16] == UInt8(ascii: ":")
        else {
            return nil
        }

        func parseDigits(_ start: Int, count: Int) -> Int64? {
            var acc: Int64 = 0
            for offset in 0..<count {
                let b = bytes[start + offset]
                guard b >= UInt8(ascii: "0"), b <= UInt8(ascii: "9") else { return nil }
                acc = acc * 10 + Int64(b - UInt8(ascii: "0"))
            }
            return acc
        }

        guard let year = parseDigits(0, count: 4),
              let month = parseDigits(5, count: 2),
              let day = parseDigits(8, count: 2),
              let hour = parseDigits(11, count: 2),
              let minute = parseDigits(14, count: 2),
              let second = parseDigits(17, count: 2)
        else {
            return nil
        }

        guard year >= 1970,
              (1...12).contains(month),
              (1...31).contains(day),
              (0...23).contains(hour),
              (0...59).contains(minute),
              (0...60).contains(second)
        else {
            return nil
        }

        var idx = 19
        if idx < bytes.count, bytes[idx] == UInt8(ascii: ".") {
            idx += 1
            let fracStart = idx
            while idx < bytes.count, bytes[idx] >= UInt8(ascii: "0"), bytes[idx] <= UInt8(ascii: "9") {
                idx += 1
            }
            guard idx > fracStart else { return nil }
        }

        if idx < bytes.count {
            let remCount = bytes.count - idx
            if remCount == 1 && (bytes[idx] == UInt8(ascii: "Z") || bytes[idx] == UInt8(ascii: "z")) {
                // Valid UTC 'Z'
            } else if bytes[idx] == UInt8(ascii: "+") || bytes[idx] == UInt8(ascii: "-") {
                let tzBytes = bytes[(idx + 1)...]
                let validZeroTz =
                    tzBytes.elementsEqual([UInt8(ascii: "0"), UInt8(ascii: "0")])
                    || tzBytes.elementsEqual([UInt8(ascii: "0"), UInt8(ascii: "0"), UInt8(ascii: "0"), UInt8(ascii: "0")])
                    || tzBytes.elementsEqual([UInt8(ascii: "0"), UInt8(ascii: "0"), UInt8(ascii: ":"), UInt8(ascii: "0"), UInt8(ascii: "0")])
                guard validZeroTz else { return nil }
            } else {
                return nil
            }
        }

        let yr = month <= 2 ? year - 1 : year
        let era = (yr >= 0 ? yr : yr - 399) / 400
        let yoe = yr - era * 400
        let mp = month > 2 ? month - 3 : month + 9
        let doy = (153 * mp + 2) / 5 + day - 1
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy
        let days = era * 146_097 + doe - 719_468
        return days * 86_400 + hour * 3_600 + minute * 60 + min(second, 59)
    }

    public static func resetCountdownShort(resetIso: String?, nowWallS: Int64) -> String? {
        guard let resetIso, let resetWallS = parseUtcWallSeconds(resetIso) else {
            return nil
        }
        let rem = resetWallS - nowWallS
        if rem <= 0 {
            return "soon"
        }
        if rem < 3_600 {
            return "\(max(1, rem / 60))m"
        }
        if rem < 86_400 {
            let h = rem / 3_600
            let m = (rem % 3_600) / 60
            return m > 0 ? "\(h)h \(m)m" : "\(h)h"
        }
        let d = rem / 86_400
        let h = (rem % 86_400) / 3_600
        return h > 0 ? "\(d)d \(h)h" : "\(d)d"
    }

    public static func invoiceMonthLabel(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let bytes = Array(trimmed.utf8)
        guard bytes.count == 6 else { return raw }
        var year = 0
        for i in 0..<4 {
            let b = bytes[i]
            guard b >= UInt8(ascii: "0"), b <= UInt8(ascii: "9") else { return raw }
            year = year * 10 + Int(b - UInt8(ascii: "0"))
        }
        var month = 0
        for i in 4..<6 {
            let b = bytes[i]
            guard b >= UInt8(ascii: "0"), b <= UInt8(ascii: "9") else { return raw }
            month = month * 10 + Int(b - UInt8(ascii: "0"))
        }
        guard (1...12).contains(month) else { return raw }
        return "\(shortMonths[month - 1]) \(year)"
    }

    public static func serviceShortName(_ label: String) -> String {
        let trimmed = label.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasSuffix(")"),
           let openIdx = trimmed.lastIndex(of: "("),
           openIdx > trimmed.startIndex
        {
            return String(trimmed[..<openIdx]).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return trimmed
    }

    public static func serviceShortPort(_ endpoint: String) -> String {
        let utf8 = endpoint.utf8
        var idx = utf8.startIndex
        while idx < utf8.endIndex {
            if utf8[idx] == UInt8(ascii: ":") {
                let digitsStart = utf8.index(after: idx)
                var cur = digitsStart
                while cur < utf8.endIndex, utf8[cur] >= UInt8(ascii: "0"), utf8[cur] <= UInt8(ascii: "9") {
                    cur = utf8.index(after: cur)
                }
                if cur > digitsStart {
                    return String(endpoint[idx..<cur])
                }
            }
            idx = utf8.index(after: idx)
        }
        return endpoint
    }

    public static func gateShortTopic(_ gateId: String) -> String {
        switch gateId {
        case "G1": return "Teardown"
        case "G2": return "SIGSTOP"
        case "G3": return "Idle cutoff"
        case "G4": return "TCP base"
        case "G5": return "GCS lock"
        case "G6": return "IAM TTL"
        case "G7": return "Live token"
        case "G8": return "MCP schema"
        case "G9": return "zstd"
        case "G10": return "sqlite_vec"
        case "G11": return "10m burn"
        case "G12": return "agy CLI"
        default: return gateId
        }
    }

    public static func gatePlainInfo(_ gateId: String) -> GatePlainInfo {
        switch gateId {
        case "G1":
            return GatePlainInfo(
                title: "Runtime teardown speed",
                purpose: "Confirms Colab stops billing quickly when unassigned.",
                isMacLocal: false
            )
        case "G2":
            return GatePlainInfo(
                title: "Runaway process kill",
                purpose: "Confirms paused jobs terminate cleanly on SIGTERM.",
                isMacLocal: false
            )
        case "G3":
            return GatePlainInfo(
                title: "Idle auto-disconnect",
                purpose: "Confirms unattended runtimes shut down when idle.",
                isMacLocal: false
            )
        case "G4":
            return GatePlainInfo(
                title: "Container network baseline",
                purpose: "Checks Colab containers expose no unexpected open ports.",
                isMacLocal: false
            )
        case "G5":
            return GatePlainInfo(
                title: "Storage upload locking",
                purpose: "Prevents partial or overwritten GCS checkpoint uploads.",
                isMacLocal: false
            )
        case "G6":
            return GatePlainInfo(
                title: "Short-lived cloud creds",
                purpose: "Confirms signed IAM credentials expire within ~6 hours.",
                isMacLocal: false
            )
        case "G7":
            return GatePlainInfo(
                title: "Ephemeral Live API token",
                purpose: "Confirms single-use 15-minute Live API tokens.",
                isMacLocal: false
            )
        case "G8":
            return GatePlainInfo(
                title: "MCP policy schemas",
                purpose: "Validates Colab and Notebook MCP tool definitions.",
                isMacLocal: false
            )
        case "G9":
            return GatePlainInfo(
                title: "Local compression (zstd)",
                purpose: "Verifies fast local zstd binary for artifact transfers.",
                isMacLocal: true
            )
        case "G10":
            return GatePlainInfo(
                title: "Python vector ext (sqlite_vec)",
                purpose: "Optional local Python sqlite_vec extension for RAG search.",
                isMacLocal: true
            )
        case "G11":
            return GatePlainInfo(
                title: "10-min CU burn calibration",
                purpose: "Measures real Compute Unit burn rate and FIFO order.",
                isMacLocal: false
            )
        case "G12":
            return GatePlainInfo(
                title: "Antigravity Quota CLI",
                purpose: "Polls live Google AI Ultra quota from the unmodified agy CLI.",
                isMacLocal: true
            )
        default:
            return GatePlainInfo(
                title: gateId,
                purpose: "Safety verification check.",
                isMacLocal: false
            )
        }
    }

    public static func commaInt(_ value: Int64) -> String {
        let neg = value < 0
        let digits = neg ? (value == Int64.min ? "9223372036854775808" : String(-value)) : String(value)
        var out = ""
        out.reserveCapacity(digits.count + digits.count / 3 + 1)
        for (idx, ch) in digits.reversed().enumerated() {
            if idx > 0 && idx % 3 == 0 {
                out.append(",")
            }
            out.append(ch)
        }
        if neg {
            out.append("-")
        }
        return String(out.reversed())
    }

    public static func mmss(_ totalSeconds: UInt64) -> String {
        let mins = Int64(totalSeconds / 60)
        let secs = Int64(totalSeconds % 60)
        return "\(pad2(mins)):\(pad2(secs))"
    }

    public static func ageShort(_ seconds: UInt64) -> String {
        if seconds < 60 {
            return "\(seconds)s"
        }
        if seconds < 3_600 {
            return "\(seconds / 60)m"
        }
        if seconds < 86_400 {
            return "\(seconds / 3_600)h"
        }
        return "\(seconds / 86_400)d"
    }
}
