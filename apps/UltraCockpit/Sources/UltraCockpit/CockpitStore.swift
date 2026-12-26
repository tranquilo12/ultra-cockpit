import AppKit
import Foundation
import Observation
import UltraCockpitCore

struct AgyQuotaRow: Equatable, Identifiable {
    let id: String
    let label: String
    let remainingPct: UInt8
    let resetCountdown: String?
    let isWeekly: Bool
    let isFocal: Bool
}

/// The answer to one operator action, with the daemon's words.
struct ActionResult: Equatable, Error {
    let ok: Bool
    let message: String
}

/// The last launch or calibration decision of the daemon.
struct AdmissionOutcome: Equatable {
    let isCalibration: Bool
    let approvalId: String?
    let profileId: String
    let leaseId: String?
    let decision: RuntimeAdmissionDecision
}

/// Asks the person for one proof. The app uses `HumanAuthBridge`.
typealias HumanAuthorizer = @Sendable (PublicIpcRequest) async throws -> HumanAuthProof

private extension PublicIpcRequest {
    /// Stop, recovery and account administration deliberately work across the whole fleet.
    var launchProfileID: String? {
        switch self {
        case .approveRuntime(let request): request.profile_id
        case .requestRuntime(let request): request.profile_id
        case .approveCalibration(let request): request.profile_id
        case .startCalibration(let request): request.profile_id
        case .approveGceBuild(let request): request.spec.profile_id
        case .requestGceBuild(let request): request.spec.profile_id
        default: nil
        }
    }
}

/// The height limit of the HUD, with its outer gutter.
enum HudMetrics {
    /// The HUD fits a 13 inch screen.
    static let maxHeight: CGFloat = 700

    /// A screen with less visible height lowers the limit.
    static func maxHeight(visibleScreenHeight: CGFloat) -> CGFloat {
        min(maxHeight, max(320, visibleScreenHeight - 8))
    }
}

/// Socket calls block their thread. A separate GCD queue adds threads when calls wait, so a slow
/// sync cannot hold back a stop as the fixed Swift task pool could.
private let ipcQueue = DispatchQueue(
    label: "local.ultra-cockpit.ipc-call", qos: .userInitiated, attributes: .concurrent)

private func callDaemon<T: Sendable>(_ body: @escaping @Sendable () throws -> T) async throws -> T {
    try await withCheckedThrowingContinuation { continuation in
        ipcQueue.async { continuation.resume(with: Result(catching: body)) }
    }
}

@MainActor
@Observable
final class CockpitStore {
    // MARK: - Observable HUD State (Updated only when HUD is open, or on open)

    private(set) var snapshot: CockpitSnapshot?
    private(set) var shmFallback: ShmStatus?
    private(set) var daemonConnected: Bool = false
    private(set) var lastDisconnectReason: String?
    private(set) var hudHeader: HudHeaderStatus = SafetyEngine.deriveHudHeader(
        snapshot: nil,
        daemonConnected: false,
        nowWallS: 0
    )
    private(set) var effectiveLedgerAgeS: UInt64 = 0
    private(set) var activeCooldownRemainingS: UInt64? = nil
    private(set) var lastShmAgeLabel: String = ""
    private(set) var sortedAgyBuckets: [AgyQuotaBucketView] = []
    private(set) var agyQuotaRows: [AgyQuotaRow] = []
    private(set) var scopedAgyQuota: AgyQuotaView? = nil
    private(set) var agyScopeTag: String = ""
    private(set) var agyIsLiveForScope: Bool = true
    private(set) var inactiveAgySummary: String? = nil
    private(set) var enabledAccounts: [AccountSnapshotView] = []
    private(set) var accountScopeOptions: [AccountScopeOption] = []
    private(set) var scopedGcpBilling: GcpBillingView? = nil
    private(set) var scopedGcpSpentUusd: Int64 = 0
    private(set) var scopedGcpCapUusd: Int64 = 36_000_000
    private(set) var scopedGcpHourlyUusd: Int64 = 0
    private(set) var sortedGates: [GateRecordView] = []
    private(set) var macLocalGates: [GateRecordView] = []
    private(set) var colabSafetyGates: [GateRecordView] = []
    private(set) var nonZeroGcpServices: [GcpServiceSpendView] = []

    // MARK: - Release 2.0 Control State

    /// Stays until the condition ends or the operator dismisses it. No timer removes it.
    private(set) var persistentStopAlert: String?
    private(set) var activeConnectionsByLeaseId: [String: RuntimeConnectionView] = [:]
    private(set) var lastAdmission: AdmissionOutcome?
    /// Approvals that this app issued, with the values that a launch must repeat.
    private(set) var issuedRuntimeApprovals: [String: RuntimeApprovalRequest] = [:]
    private(set) var issuedRuntimeJobLabels: [String: String] = [:]
    private(set) var gceStatus: GceStatusView?
    private(set) var gceStatusUnavailable: Bool = false
    /// Approvals and launches. Separate from `isBusyAction`, so a sync never blocks them.
    private(set) var isControlBusy: Bool = false
    private(set) var ledgerAgeKnown: Bool = false
    /// The clock of the Control Centre. It advances only while a surface is visible.
    private(set) var clockWallS: Int64 = Int64(Date().timeIntervalSince1970)
    private var stopsInFlight: [String: Set<String>] = [:]

    var lastAdmissionDecision: RuntimeAdmissionDecision? { lastAdmission?.decision }
    #if DEBUG
    /// Display state for the offscreen renderer. A calibration start needs a real Touch ID prompt,
    /// so a test cannot reach its refusal through the socket. This sends nothing to the daemon.
    func showAdmissionForRendering(_ outcome: AdmissionOutcome) {
        lastAdmission = outcome
    }

    /// Tests answer here, because a Touch ID prompt needs a person. The release build has no
    /// such member.
    @ObservationIgnored var authorizerForTesting: HumanAuthorizer?
    #endif
    /// Independent of `isBusyAction`: a stop never waits for a sync or a probe.
    var isStoppingAction: Bool { !stopsInFlight.isEmpty }
    var stoppingLeaseIds: Set<String> { stopsInFlight.values.reduce(into: []) { $0.formUnion($1) } }

    var statusBanner: String?
    var isBusyAction: Bool = false
    /// The HUD body scrolls inside this height.
    var hudMaxHeight: CGFloat = HudMetrics.maxHeight
    @ObservationIgnored private var selectionRevision: UInt64 = 0
    var selectedAccountId: String? {
        didSet {
            if oldValue != selectedAccountId {
                selectionRevision &+= 1
                UserDefaults.standard.set(selectedAccountId ?? "", forKey: "ultraCockpit.selectedAccountId")
                if isPanelVisible {
                    syncHudPropertiesFromLatest()
                }
            }
        }
    }
    var activeTab: HudTab {
        didSet {
            if oldValue != activeTab {
                UserDefaults.standard.set(activeTab.rawValue, forKey: "ultraCockpit.activeTab")
            }
        }
    }
    var isPinned: Bool = false {
        didSet {
            if oldValue != isPinned {
                onPinnedChanged?(isPinned)
            }
        }
    }
    /// Both layouts share the same window. Changing layout must not restart the ticker or IPC.
    var isPanelVisible = false {
        didSet {
            guard oldValue != isPanelVisible else { return }
            currentWallS = Int64(Date().timeIntervalSince1970)
            if isPanelVisible {
                syncHudPropertiesFromLatest()
                Task { _ = await self.refreshGceStatus() }
            } else {
                invalidateGceStatus()
            }
            updateTickTimer()
            emitMenuBarIfChanged()
        }
    }

    private(set) var isAuthenticating = false

    // MARK: - Background Push State (Ignored by SwiftUI while HUD is closed)

    @ObservationIgnored private var inFlightGceRefresh: Task<GceStatusView?, Never>?
    @ObservationIgnored private var gceConnectionEpoch: UInt64 = 0
    @ObservationIgnored private var lastDaemonInstanceId: UInt64?
    @ObservationIgnored private var connectionGeneration: UInt64 = 0
    @ObservationIgnored private var latestSnapshot: CockpitSnapshot?
    @ObservationIgnored private var latestShmFallback: ShmStatus?
    @ObservationIgnored private var latestDaemonConnected: Bool = false
    @ObservationIgnored private var latestDisconnectReason: String?
    @ObservationIgnored private var currentWallS: Int64
    @ObservationIgnored private var lastEmittedMenuBar: MenuBarPresentation?

    @ObservationIgnored var onMenuBarChanged: ((MenuBarPresentation) -> Void)?
    @ObservationIgnored var onPinnedChanged: ((Bool) -> Void)?
    @ObservationIgnored var onHumanAuthFinished: (() -> Void)?

    @ObservationIgnored private let socketPath: String
    @ObservationIgnored private let shmClient: StatusShmClient
    @ObservationIgnored private let ipcClient: UnixIpcClient
    @ObservationIgnored private var subscriber: UnixPushSubscriber?
    @ObservationIgnored private var tickTimer: Timer?
    @ObservationIgnored private var stopAlerts = StopAlertState()
    @ObservationIgnored private var retryKeys = RetryKeys()

    init(
        socketPath: String = UnixIpcPaths.defaultSocketPath,
        shmPath: String = StatusShmClient.defaultPath
    ) {
        self.socketPath = socketPath
        self.shmClient = StatusShmClient(path: shmPath)
        self.ipcClient = UnixIpcClient(socketPath: socketPath)
        self.currentWallS = Int64(Date().timeIntervalSince1970)
        let saved = UserDefaults.standard.string(forKey: "ultraCockpit.activeTab")
        self.activeTab = saved.flatMap(HudTab.init(rawValue:)) ?? .overview
        let savedAccount = UserDefaults.standard.string(forKey: "ultraCockpit.selectedAccountId")
        self.selectedAccountId = (savedAccount?.isEmpty == false) ? savedAccount : nil
    }

    var selectedAccount: AccountSnapshotView? {
        guard let id = selectedAccountId else { return nil }
        return enabledAccounts.first { $0.profile.profileId == id }
    }

    /// A single enabled profile has no picker. Never substitute another profile for a saved ID.
    var displayedAccount: AccountSnapshotView? {
        selectedAccountId == nil && enabledAccounts.count == 1 ? enabledAccounts.first : selectedAccount
    }

    var liveWallS: Int64 {
        currentWallS
    }

    func start() {
        guard subscriber == nil else { return }

        // Instant zero-syscall hydration from 4 KiB status.shm while UDS Subscribe connects
        refreshShm()
        currentWallS = Int64(Date().timeIntervalSince1970)
        emitMenuBarIfChanged()

        let sub = UnixPushSubscriber.v4(
            socketPath: socketPath,
            onSnapshot: { [weak self] snap in
                Task { @MainActor [weak self] in
                    self?.applyPushSnapshot(snap)
                }
            },
            onDisconnected: { [weak self] reason in
                Task { @MainActor [weak self] in
                    self?.handleDisconnected(reason: reason)
                }
            }
        )
        self.subscriber = sub
        sub.start()
    }

    func stop() {
        tickTimer?.invalidate()
        tickTimer = nil
        subscriber?.stop()
        subscriber = nil
        shmClient.closeMapping()
    }

    // MARK: - AppKit Non-Observed Accessors

    var isDaemonConnectedLive: Bool {
        latestDaemonConnected
    }

    var currentMenuBar: MenuBarPresentation {
        SafetyEngine.deriveMenuBar(
            snapshot: latestSnapshot,
            shmFallback: latestShmFallback,
            daemonConnected: latestDaemonConnected,
            nowWallS: currentWallS,
            showsCountdown: isPanelVisible
        )
    }

    // MARK: - Push & Timer Lifecycle

    private func refreshShm() {
        latestShmFallback = shmClient.readConsistent()
        if let id = latestShmFallback?.daemonInstanceId, id != 0 {
            if DaemonInstanceTracker.changed(previous: lastDaemonInstanceId, current: id) {
                connectionGeneration &+= 1
                latestSnapshot = nil
                snapshot = nil
                // The proxies and the approval details belong to the old daemon.
                activeConnectionsByLeaseId = [:]
                issuedRuntimeApprovals = [:]
                issuedRuntimeJobLabels = [:]
                lastAdmission = nil
                invalidateGceStatus()
                gceStatusUnavailable = true
            }
            lastDaemonInstanceId = id
        }
    }

    private func applyPushSnapshot(_ snap: CockpitSnapshot) {
        refreshShm()
        if let cur = latestSnapshot, snap.snapshotSeq < cur.snapshotSeq && latestDaemonConnected {
            return
        }
        guard snap.protocolVersion == 3 || snap.protocolVersion == 4 else {
            handleDisconnected(reason: "Update the daemon and menu bar application together.")
            return
        }
        latestSnapshot = snap
        latestDaemonConnected = snap.daemonConnected
        latestDisconnectReason = nil
        currentWallS = Int64(Date().timeIntervalSince1970)

        // Also with no visible surface: a stop alert must be there when the person opens one.
        stopAlerts.ingest(snap, gceLeases: gceStatus?.gce_leases)
        publishStopAlert()
        let live = SafetyEngine.liveConnections(activeConnectionsByLeaseId, snapshot: snap)
        if live != activeConnectionsByLeaseId {
            activeConnectionsByLeaseId = live
        }

        if isPanelVisible {
            syncHudPropertiesFromLatest()
            Task { _ = await self.refreshGceStatus() }
        }
        updateTickTimer()
        emitMenuBarIfChanged()
    }

    private func publishStopAlert() {
        if persistentStopAlert != stopAlerts.message {
            persistentStopAlert = stopAlerts.message
        }
    }

    func dismissStopAlert() {
        stopAlerts.dismiss()
        publishStopAlert()
    }

    private func invalidateGceStatus() {
        gceConnectionEpoch &+= 1
        inFlightGceRefresh?.cancel()
        inFlightGceRefresh = nil
        gceStatus = nil
    }

    private func handleDisconnected(reason: String?) {
        connectionGeneration &+= 1
        latestDaemonConnected = false
        latestDisconnectReason = reason
        invalidateGceStatus()
        gceStatusUnavailable = true
        currentWallS = Int64(Date().timeIntervalSince1970)
        refreshShm()

        if isPanelVisible {
            syncHudPropertiesFromLatest()
        }
        updateTickTimer()
        emitMenuBarIfChanged()
    }

    private func syncHudPropertiesFromLatest() {
        if snapshot != latestSnapshot {
            snapshot = latestSnapshot
        }
        if shmFallback != latestShmFallback {
            shmFallback = latestShmFallback
        }
        if daemonConnected != latestDaemonConnected {
            daemonConnected = latestDaemonConnected
        }
        if lastDisconnectReason != latestDisconnectReason {
            lastDisconnectReason = latestDisconnectReason
        }

        let nextAccounts = latestSnapshot.map(LaunchScope.enabledAccounts(in:)) ?? []
        if enabledAccounts != nextAccounts {
            enabledAccounts = nextAccounts
        }
        if let selId = selectedAccountId,
           latestSnapshot != nil,
           !nextAccounts.contains(where: { $0.profile.profileId == selId })
        {
            selectedAccountId = nil
        }
        let activeAcct = displayedAccount

        // Scope Agy quota (Decision 3A: live for active CLI account, timestamped cached snapshot for inactive)
        let resolvedAgy: AgyQuotaView?
        let isLiveAgy: Bool
        if let acct = activeAcct {
            resolvedAgy = acct.agy?.quota
            isLiveAgy = acct.agy?.isActiveCliAccount ?? false
        } else {
            let liveOwner = nextAccounts.first { $0.agy?.isActiveCliAccount == true }
            resolvedAgy = liveOwner?.agy?.quota ?? latestSnapshot?.agyQuota
            isLiveAgy = true
        }
        if scopedAgyQuota != resolvedAgy {
            scopedAgyQuota = resolvedAgy
        }
        if agyIsLiveForScope != isLiveAgy {
            agyIsLiveForScope = isLiveAgy
        }

        let nextAgy: [AgyQuotaBucketView]
        if let q = resolvedAgy, q.ok, !q.buckets.isEmpty {
            nextAgy = q.buckets.sorted { lhs, rhs in
                let l = CockpitFormatters.agyBucketSortOrder(lhs)
                let r = CockpitFormatters.agyBucketSortOrder(rhs)
                return l == r ? lhs.id < rhs.id : l < r
            }
        } else {
            nextAgy = []
        }
        if sortedAgyBuckets != nextAgy {
            sortedAgyBuckets = nextAgy
        }

        // Scope GCP spend & billed services
        if let acct = activeAcct {
            let nextBilling = acct.gcpBilling
            if scopedGcpBilling != nextBilling { scopedGcpBilling = nextBilling }
            if scopedGcpSpentUusd != acct.gcpSpentUusd { scopedGcpSpentUusd = acct.gcpSpentUusd }
            if scopedGcpCapUusd != acct.gcpActiveCapUusd { scopedGcpCapUusd = acct.gcpActiveCapUusd }
            if scopedGcpHourlyUusd != acct.gcpHourlyUusd { scopedGcpHourlyUusd = acct.gcpHourlyUusd }
            let nextGcpSvcs = (acct.gcpBilling?.topServices ?? [])
                .filter { $0.grossUusd != 0 || $0.creditsUusd != 0 }
            if nonZeroGcpServices != nextGcpSvcs {
                nonZeroGcpServices = nextGcpSvcs
            }
        } else {
            let nextBilling = latestSnapshot?.gcpBilling
            let nextSpent = latestSnapshot?.allowances.gcpSpentUusd ?? latestShmFallback?.gcpSpentUusd ?? 0
            let nextCap = latestSnapshot?.allowances.gcpActiveCapUusd ?? 36_000_000
            let nextHourly = latestSnapshot?.allowances.gcpHourlyUusd ?? latestShmFallback?.gcpHourlyUusd ?? 0
            if scopedGcpBilling != nextBilling { scopedGcpBilling = nextBilling }
            if scopedGcpSpentUusd != nextSpent { scopedGcpSpentUusd = nextSpent }
            if scopedGcpCapUusd != nextCap { scopedGcpCapUusd = nextCap }
            if scopedGcpHourlyUusd != nextHourly { scopedGcpHourlyUusd = nextHourly }
            let nextGcpSvcs = (latestSnapshot?.gcpBilling?.topServices ?? [])
                .filter { $0.grossUusd != 0 || $0.creditsUusd != 0 }
            if nonZeroGcpServices != nextGcpSvcs {
                nonZeroGcpServices = nextGcpSvcs
            }
        }

        let nextGates = (latestSnapshot?.gates ?? []).sorted { $0.gateSeq < $1.gateSeq }
        if sortedGates != nextGates {
            sortedGates = nextGates
        }

        let gateById = Dictionary(nextGates.map { ($0.gateId, $0) }, uniquingKeysWith: { first, _ in first })
        let nextMacGates = ["G12", "G9", "G10"].compactMap { gateById[$0] }
        if macLocalGates != nextMacGates {
            macLocalGates = nextMacGates
        }

        let nextColabGates = nextGates.filter { !CockpitFormatters.gatePlainInfo($0.gateId).isMacLocal }
        if colabSafetyGates != nextColabGates {
            colabSafetyGates = nextColabGates
        }

        // Compute time-derived rows AFTER sortedAgyBuckets & accounts are updated so opening the HUD is immediately consistent.
        syncTimeDerivedHudProperties()
    }

    private func syncTimeDerivedHudProperties() {
        let nextHeader = SafetyEngine.deriveHudHeader(
            snapshot: latestSnapshot,
            daemonConnected: latestDaemonConnected,
            selectedAccountId: selectedAccountId,
            nowWallS: currentWallS
        )
        if hudHeader != nextHeader {
            hudHeader = nextHeader
        }

        // Build AccountScopeSwitch options with live per-account status dots
        let connected = latestDaemonConnected && (latestSnapshot?.daemonConnected ?? false)
        var nextScopeOpts: [AccountScopeOption] = []
        if enabledAccounts.count > 1 {
            nextScopeOpts.append(
                AccountScopeOption(
                    id: "",
                    profileId: nil,
                    label: "All (\(enabledAccounts.count))",
                    dotTone: nil,
                    outlinedDot: false
                )
            )
            for acct in enabledAccounts {
                let mon = acct.scopedMonitor
                let cur = mon?.current(at: currentWallS, connected: connected)
                let dotTone: SemanticTone
                let outlined: Bool
                if acct.duplicateOfProfileId != nil {
                    dotTone = .warning
                    outlined = false
                } else if let cur {
                    if cur.balanceMcu <= acct.colabFloorMcu {
                        dotTone = .critical
                    } else if cur.rateMcuH > 0 {
                        dotTone = .active
                    } else {
                        dotTone = .neutral
                    }
                    outlined = false
                } else {
                    dotTone = .muted
                    outlined = true
                }
                nextScopeOpts.append(
                    AccountScopeOption(
                        id: acct.profile.profileId,
                        profileId: acct.profile.profileId,
                        label: acct.profile.alias,
                        dotTone: dotTone,
                        outlinedDot: outlined
                    )
                )
            }
        }
        if accountScopeOptions != nextScopeOpts {
            accountScopeOptions = nextScopeOpts
        }

        // Compute Agy scope tags & inactive snapshot summary (Decision 3A)
        let activeAcct = displayedAccount
        let nextAgyTag: String
        let nextInactiveSummary: String?
        if let acct = activeAcct {
            if acct.agy?.isActiveCliAccount == true {
                if let q = acct.agy?.quota, q.ok {
                    nextAgyTag = "Live · agy \(q.cliVersion)"
                } else {
                    nextAgyTag = "Live · \(acct.profile.shortCode)"
                }
            } else if let obs = acct.agy?.observedWallS ?? acct.agy?.quota?.observedWallS, currentWallS >= obs {
                nextAgyTag = "Inactive · \(CockpitFormatters.ageShort(UInt64(currentWallS - obs))) ago"
            } else {
                nextAgyTag = "Inactive in agy"
            }
            nextInactiveSummary = nil
        } else {
            let liveOwner = enabledAccounts.first { $0.agy?.isActiveCliAccount == true }
            if let q = scopedAgyQuota, q.ok {
                if let owner = liveOwner, enabledAccounts.count > 1 {
                    nextAgyTag = "Live · \(owner.profile.shortCode)"
                } else if enabledAccounts.count > 1 {
                    nextAgyTag = "Live · Unlinked"
                } else {
                    nextAgyTag = "agy \(q.cliVersion)"
                }
            } else {
                nextAgyTag = ""
            }
            if enabledAccounts.count > 1 {
                let inactiveParts: [String] = enabledAccounts
                    .filter { $0.agy?.isActiveCliAccount != true }
                    .map { acct in
                        if let q = acct.agy?.quota, q.ok,
                           let h = SafetyEngine.primaryAgyHeadlineQuota(agyQuota: q)
                        {
                            let obs = acct.agy?.observedWallS ?? q.observedWallS
                            let ageStr = obs.map {
                                currentWallS >= $0 ? " · \(CockpitFormatters.ageShort(UInt64(currentWallS - $0))) ago" : ""
                            } ?? ""
                            let win = h.windowBadge.isEmpty ? "" : " \(h.windowBadge)"
                            return "\(acct.profile.shortCode) cached · \(h.remainingPct)%\(win)\(ageStr)"
                        }
                        return "\(acct.profile.shortCode) · Inactive in agy"
                    }
                nextInactiveSummary = inactiveParts.isEmpty ? nil : inactiveParts.joined(separator: "  |  ")
            } else {
                nextInactiveSummary = nil
            }
        }
        // With no daemon, each quota value on screen is an old one.
        let shownAgyTag = latestDaemonConnected || nextAgyTag.isEmpty ? nextAgyTag : "Last known"
        if agyScopeTag != shownAgyTag { agyScopeTag = shownAgyTag }
        if inactiveAgySummary != nextInactiveSummary { inactiveAgySummary = nextInactiveSummary }

        let knownAge = latestSnapshot.flatMap {
            SafetyEngine.knownLedgerAgeS(
                snapshot: $0, accountId: selectedAccountId, nowWallS: currentWallS)
        }
        let nextAge = knownAge ?? latestSnapshot.map {
            SafetyEngine.effectiveLedgerAgeS(snapshot: $0, nowWallS: currentWallS)
        } ?? 0
        let nextCooldown: UInt64?
        if let snap = latestSnapshot, latestDaemonConnected && snap.daemonConnected {
            nextCooldown = SafetyEngine.remainingCooldownS(snapshot: snap, nowWallS: currentWallS)
        } else {
            nextCooldown = nil
        }
        if ledgerAgeKnown != (knownAge != nil) {
            ledgerAgeKnown = knownAge != nil
        }
        if clockWallS != currentWallS {
            clockWallS = currentWallS
        }
        if effectiveLedgerAgeS != nextAge {
            effectiveLedgerAgeS = nextAge
        }
        if activeCooldownRemainingS != nextCooldown {
            activeCooldownRemainingS = nextCooldown
        }

        let nextShmLabel: String
        if !latestDaemonConnected, let shm = latestShmFallback {
            let elapsed = UInt64(max(0, currentWallS - shm.capturedWallS))
            nextShmLabel = shm.ledgerAgeKnown ? "Last snapshot seq \(shm.snapshotSeq) · \(CockpitFormatters.ageShort(elapsed)) ago" : "Age unknown"
        } else {
            nextShmLabel = ""
        }
        if lastShmAgeLabel != nextShmLabel {
            lastShmAgeLabel = nextShmLabel
        }

        let headline = SafetyEngine.primaryAgyHeadlineQuota(
            agyQuota: scopedAgyQuota,
            fallbackLabel: activeAcct == nil ? (latestSnapshot?.allowances.codingWindowLabel ?? "") : ""
        )
        var focalAssigned = false
        let nextRows: [AgyQuotaRow] = sortedAgyBuckets.map { bucket in
            let wLower = bucket.window.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let isWeekly = (wLower == "weekly" || wLower == "7d")
            let isFiveHour = (wLower == "5h")
            let isGemini = bucket.group.localizedCaseInsensitiveContains("gemini")
            let matchesFocal: Bool
            if !focalAssigned, let h = headline, isGemini {
                matchesFocal = (h.isWeekly && isWeekly)
                    || (!h.isWeekly && h.windowBadge == "5h" && isFiveHour)
                    || h.windowBadge.isEmpty
            } else {
                matchesFocal = false
            }
            if matchesFocal {
                focalAssigned = true
            }
            return AgyQuotaRow(
                id: bucket.id,
                label: CockpitFormatters.agyBucketDisplayLabel(group: bucket.group, window: bucket.window),
                remainingPct: bucket.remainingPct,
                resetCountdown: CockpitFormatters.resetCountdownShort(resetIso: bucket.resetIso, nowWallS: currentWallS),
                isWeekly: isWeekly,
                isFocal: matchesFocal
            )
        }
        if agyQuotaRows != nextRows {
            agyQuotaRows = nextRows
        }
    }

    private func updateTickTimer() {
        // Run the ticker only while a surface is visible.
        let shouldRun = isPanelVisible
        if shouldRun && tickTimer == nil {
            let timer = Timer(timeInterval: 1.0, repeats: true) { [weak self] _ in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.currentWallS = Int64(Date().timeIntervalSince1970)
                    if self.isPanelVisible {
                        self.syncTimeDerivedHudProperties()
                    }
                    if !self.isPanelVisible {
                        self.updateTickTimer()
                    }
                    self.emitMenuBarIfChanged()
                }
            }
            RunLoop.main.add(timer, forMode: .common)
            tickTimer = timer
        } else if !shouldRun && tickTimer != nil {
            tickTimer?.invalidate()
            tickTimer = nil
        }
    }

    private func emitMenuBarIfChanged() {
        let next = currentMenuBar
        if next != lastEmittedMenuBar {
            lastEmittedMenuBar = next
            onMenuBarChanged?(next)
        }
    }

    // MARK: - Operator Actions (IPC v4)

    private static func describe(code: String, message: String) -> String {
        let text = "\(code): \(message)"
        return code == "peer_not_trusted"
            ? text + ". Only the signed app can send this request."
            : text
    }

    /// One routine request that answers with a snapshot.
    private func runRoutine(
        _ request: PublicIpcRequest,
        timeout: Double,
        failure: String,
        success: @escaping @MainActor (CockpitSnapshot?, String?) -> Void
    ) {
        guard !isBusyAction else { return }
        isBusyAction = true
        let generation = connectionGeneration
        let client = ipcClient
        Task {
            do {
                let response = try await callDaemon {
                    try client.sendCommandV4(request, timeoutSec: timeout)
                }
                isBusyAction = false
                refreshShm()
                guard generation == connectionGeneration else {
                    showBanner("The connection changed. Refresh the current account.")
                    return
                }
                switch response.payload {
                case .snapshot(let snap) where response.ok:
                    applyPushSnapshot(snap)
                    success(snap, nil)
                case .ack(let message) where response.ok:
                    success(nil, message)
                case .error(let code, let message):
                    showBanner("\(failure): \(Self.describe(code: code, message: message))")
                default:
                    showBanner("\(failure): unexpected reply")
                }
            } catch {
                isBusyAction = false
                showBanner("\(failure): \(error.localizedDescription)")
            }
        }
    }

    func syncTelemetry(colabOnly: Bool = false) {
        guard !isBusyAction else { return }
        let scopedAccount = colabOnly ? displayedAccount : nil
        let request: PublicIpcRequest
        if let acct = scopedAccount {
            showBanner("Checking \(acct.profile.alias) Colab…")
            request = .refreshColabAccount(
                RefreshColabAccountRequest(profile_id: acct.profile.profileId))
        } else {
            showBanner(colabOnly ? "Checking all Colab accounts…" : "Telemetry check…")
            request = colabOnly ? .refreshColab : .syncTelemetryWait
        }
        runRoutine(request, timeout: 25.0, failure: "Sync failed") { [self] snap, message in
            guard let snap else {
                showBanner(message ?? "No new snapshot")
                return
            }
            if let acct = scopedAccount,
               let updated = snap.accounts.first(where: { $0.profile.profileId == acct.profile.profileId }),
               let mon = updated.scopedMonitor
            {
                showBanner("\(acct.profile.shortCode) · \(mon.connection(at: currentWallS, connected: latestDaemonConnected))")
            } else if snap.accounts.filter({ $0.profile.enabled }).count > 1 {
                let fresh = snap.accounts.filter {
                    $0.profile.enabled
                        && $0.duplicateOfProfileId == nil
                        && $0.scopedMonitor?.current(at: currentWallS, connected: latestDaemonConnected) != nil
                }.count
                showBanner("Synced \(fresh)/\(snap.accounts.filter(\.profile.enabled).count) accounts")
            } else {
                showBanner(snap.colabApi?.monitor?.connection(at: currentWallS, connected: latestDaemonConnected) ?? "Colab data unavailable")
            }
        }
    }

    /// Check one Colab account, also when the HUD has another scope.
    func refreshAccount(_ profileId: String) {
        guard !isBusyAction else { return }
        showBanner("Checking \(profileId) Colab…")
        runRoutine(
            .refreshColabAccount(RefreshColabAccountRequest(profile_id: profileId)),
            timeout: 25.0, failure: "Check failed"
        ) { [self] _, message in
            showBanner(message ?? "Checked \(profileId)")
        }
    }

    func setActiveAgyAccount(profileId: String) {
        guard !isBusyAction else { return }
        let alias = enabledAccounts.first(where: { $0.profile.profileId == profileId })?.profile.alias ?? profileId
        showBanner("Tagging live agy to \(alias)…")
        runRoutine(
            .setActiveAgyAccount(SetActiveAgyAccountRequest(profile_id: profileId)),
            timeout: 10.0, failure: "Switch failed"
        ) { [self] _, _ in
            showBanner("Live agy polling tagged to \(alias)")
        }
    }

    func runProbes() {
        guard !isBusyAction else { return }
        showBanner("Running G9/G10/G12 & Mac doctor probes…")
        runRoutine(.runLocalProbes, timeout: 15.0, failure: "Probes failed") { [self] _, _ in
            showBanner("Probes updated")
        }
    }

    func runDoctor() {
        guard !isBusyAction else { return }
        showBanner("Running read-only host doctor…")
        runRoutine(.runDoctor, timeout: 10.0, failure: "Doctor failed") { [self] snap, message in
            guard let snap else {
                showBanner(message ?? "Host doctor finished")
                return
            }
            showBanner(snap.doctor.allPassed ? "Host doctor: PASS" : "Host doctor: attention needed")
        }
    }

    // MARK: - Tier 1: Stop and Disconnect (no prompt, never behind another action)

    func stopSelected(leaseIds: [String], reason: String) {
        let ids = leaseIds.sorted()
        guard !ids.isEmpty else { return }
        let request = PublicIpcRequest.stopSelected(
            StopSelectedRequest(lease_ids: ids, reason: reason))
        sendStop(request, leaseIds: ids, stopsAll: false)
    }

    var canConfirmStopAll: Bool {
        daemonConnected && snapshot?.daemonConnected == true && gceStatus != nil
    }

    /// `expectedLeaseIds` is the set that the person saw. The daemon refuses a different set.
    func stopAllConfirmed(expectedLeaseIds: [String], reason: String) {
        guard !expectedLeaseIds.isEmpty else { return }
        // A push can arrive after SwiftUI draws the confirmation but before the click.
        // The independent single-runtime stop remains available with last-known data.
        guard canConfirmStopAll, latestDaemonConnected, let snapshot = latestSnapshot, let gceStatus else {
            showBanner("Refresh runtime status before Stop All.")
            return
        }
        let openIDs = SafetyEngine.openLeaseIds(snapshot, gceLeases: gceStatus.gce_leases)
        guard expectedLeaseIds.sorted() == openIDs else {
            showBanner("The open runtimes changed. Review all accounts again.")
            return
        }
        let request = PublicIpcRequest.stopAllConfirmed(
            StopAllConfirmedRequest(expected_lease_ids: openIDs, reason: reason))
        sendStop(request, leaseIds: openIDs, stopsAll: true)
    }

    private func sendStop(_ request: PublicIpcRequest, leaseIds: [String], stopsAll: Bool) {
        let idempotencyKey = retryKeys.key(for: request)
        // The same request is already on its way.
        guard stopsInFlight[idempotencyKey] == nil else { return }
        stopsInFlight[idempotencyKey] = Set(leaseIds)
        showBanner("Sending stop for \(leaseIds.count) lease(s)…")
        let client = ipcClient
        Task {
            defer {
                stopsInFlight[idempotencyKey] = nil
                publishStopAlert()
            }
            do {
                let response = try await callDaemon {
                    try client.sendCommandV4(request, idempotencyKey: idempotencyKey, timeoutSec: 5.0)
                }
                retryKeys.settle(request)
                switch response.payload {
                case .stopAccepted(let outcome, let affected, _) where response.ok:
                    stopAlerts.recordAccepted(leaseIds: leaseIds, stopsAll: stopsAll)
                    leaseIds.forEach { activeConnectionsByLeaseId[$0] = nil }
                    showBanner("\(outcome.label) · \(affected.count) lease(s)")
                    if stopsAll {
                        invalidateGceStatus()
                        Task { _ = await self.refreshGceStatus() }
                    }
                case .error(let code, let message):
                    invalidateGceStatus()
                    stopAlerts.recordFailure(
                        leaseIds: leaseIds, stopsAll: stopsAll,
                        message: "Stop refused for \(leaseIds.joined(separator: ", ")). \(code): \(message)")
                    Task { _ = await self.refreshGceStatus() }
                default:
                    invalidateGceStatus()
                    stopAlerts.recordFailure(
                        leaseIds: leaseIds, stopsAll: stopsAll,
                        message: "Stop result unknown for \(leaseIds.joined(separator: ", ")): unexpected reply.")
                    Task { _ = await self.refreshGceStatus() }
                }
            } catch {
                invalidateGceStatus()
                stopAlerts.recordFailure(
                    leaseIds: leaseIds, stopsAll: stopsAll,
                    message: "Stop result unknown for \(leaseIds.joined(separator: ", ")). "
                        + "\(error.localizedDescription). Check Google Colab, then send the stop again.")
                Task { _ = await self.refreshGceStatus() }
            }
        }
    }

    /// Close the local loopback proxy. The Colab runtime continues to run.
    func disconnect(leaseId: String, connectionId: String?) {
        let request = PublicIpcRequest.disconnect(
            DisconnectRequest(lease_id: leaseId, connection_id: connectionId))
        let client = ipcClient
        Task {
            do {
                let response = try await callDaemon {
                    try client.sendCommandV4(request, timeoutSec: 5.0)
                }
                switch response.payload {
                case .ack(let message) where response.ok:
                    activeConnectionsByLeaseId[leaseId] = nil
                    showBanner(message)
                case .error(let code, let message):
                    showBanner("Disconnect failed: \(Self.describe(code: code, message: message))")
                default:
                    showBanner("Disconnect failed: unexpected reply")
                }
            } catch {
                showBanner("Disconnect failed: \(error.localizedDescription)")
            }
        }
    }

    // MARK: - Tier 2 (Touch ID) and Tier 3 (signed app)

    /// Check the latest profile, including the verified identity, at the point of use.
    private func launchProfile(_ id: String) -> AccountProfileView? {
        guard isPanelVisible, latestDaemonConnected,
              selectedAccountId == nil || selectedAccountId == id,
              let latestSnapshot,
              let account = latestSnapshot.accounts.first(where: { $0.profile.profileId == id }),
              LaunchScope.profileIssue(account, in: latestSnapshot) == nil else { return nil }
        return account.profile
    }

    /// Run one control request. `read` takes the successful payload, or returns `nil` if the
    /// payload is not the expected one.
    private func control(
        _ request: PublicIpcRequest,
        needsApproval: Bool,
        timeout: Double,
        keepKeyOnUnknownResult: Bool = false,
        validate: () -> String? = { nil },
        read: (PublicIpcPayload) -> ActionResult?
    ) async -> ActionResult {
        guard !isControlBusy else {
            return ActionResult(ok: false, message: "Another approval or launch is in progress.")
        }
        if let issue = validate() { return finish(ActionResult(ok: false, message: issue)) }
        let selection = selectionRevision
        let profile = request.launchProfileID.flatMap(launchProfile)
        if request.launchProfileID != nil && profile == nil {
            return finish(ActionResult(ok: false, message: "Select a connected, verified account before launch."))
        }
        guard latestDaemonConnected else {
            return finish(ActionResult(ok: false, message: "Wait for a connection to the daemon."))
        }
        let generation = connectionGeneration
        isControlBusy = true
        defer { isControlBusy = false }

        var proof: HumanAuthProof?
        if needsApproval {
            isAuthenticating = true
            defer {
                isAuthenticating = false
                onHumanAuthFinished?()
            }
            do {
                proof = try await authorize(request)
            } catch {
                return finish(ActionResult(
                    ok: false, message: "No approval: \(error.localizedDescription)"))
            }
            // The identity or connection can change while the system prompt is open.
            guard generation == connectionGeneration, latestDaemonConnected else {
                return finish(ActionResult(ok: false, message: "The connection changed. Review the request again."))
            }
            if let issue = validate() { return finish(ActionResult(ok: false, message: issue)) }
            if let profile {
                guard selection == selectionRevision, launchProfile(profile.profileId) == profile else {
                    return finish(ActionResult(ok: false, message: "The account or connection changed. Review the request again."))
                }
            }
        }

        let key = keepKeyOnUnknownResult
            ? retryKeys.key(for: request)
            : UUID().uuidString.lowercased()
        let client = ipcClient
        let humanAuth = proof
        do {
            let response = try await callDaemon {
                try client.sendCommandV4(
                    request, idempotencyKey: key, humanAuth: humanAuth, timeoutSec: timeout)
            }
            guard generation == connectionGeneration, latestDaemonConnected else {
                return finish(ActionResult(ok: false, message: "The connection changed. Check the result before you retry."))
            }
            retryKeys.settle(request)
            if case .error(let code, let message) = response.payload {
                return finish(ActionResult(
                    ok: false, message: Self.describe(code: code, message: message)))
            }
            return finish(read(response.payload)
                ?? ActionResult(ok: false, message: "The daemon sent an unexpected reply."))
        } catch {
            return finish(ActionResult(
                ok: false,
                message: "Result unknown: \(error.localizedDescription). Check the list before you try again."))
        }
    }

    private func authorize(_ request: PublicIpcRequest) async throws -> HumanAuthProof {
        #if DEBUG
        if let authorizerForTesting { return try await authorizerForTesting(request) }
        #endif
        return try await HumanAuthBridge().authorize(request)
    }

    private func finish(_ result: ActionResult) -> ActionResult {
        showBanner(result.message)
        return result
    }

    private func acknowledged(_ payload: PublicIpcPayload) -> ActionResult? {
        guard case .ack(let message) = payload else { return nil }
        return ActionResult(ok: true, message: message)
    }

    @discardableResult
    func approveRuntime(
        _ request: RuntimeApprovalRequest, jobLabel: String? = nil
    ) async -> ActionResult {
        await control(.approveRuntime(request), needsApproval: true, timeout: 10.0) { payload in
            guard case .approvalIssued(let approval) = payload else { return nil }
            issuedRuntimeApprovals[approval.approval_id] = request
            if let jobLabel { issuedRuntimeJobLabels[approval.approval_id] = jobLabel }
            return ActionResult(ok: true, message: "Approved \(approval.approval_id)")
        }
    }

    @discardableResult
    func approveCalibration(_ request: CalibrationApprovalRequest) async -> ActionResult {
        await control(.approveCalibration(request), needsApproval: true, timeout: 10.0) { payload in
            guard case .approvalIssued(let approval) = payload else { return nil }
            return ActionResult(ok: true, message: "Approved \(approval.approval_id)")
        }
    }

    /// Record an admitted or refused launch. The refusal reasons stay visible.
    private func admissionResult(
        _ payload: PublicIpcPayload, isCalibration: Bool, approvalId: String?, profileId: String
    ) -> ActionResult? {
        switch payload {
        case .runtimeAdmitted(let leaseId, let decision):
            lastAdmission = AdmissionOutcome(
                isCalibration: isCalibration, approvalId: approvalId, profileId: profileId,
                leaseId: leaseId, decision: decision)
            if let approvalId, !isCalibration {
                issuedRuntimeApprovals[approvalId] = nil
                issuedRuntimeJobLabels[approvalId] = nil
            }
            return ActionResult(ok: true, message: "Admitted \(leaseId)")
        case .runtimeRejected(let decision):
            lastAdmission = AdmissionOutcome(
                isCalibration: isCalibration, approvalId: approvalId, profileId: profileId,
                leaseId: nil, decision: decision)
            return ActionResult(
                ok: false,
                message: "Refused: \(SafetyEngine.refusalLines(decision).joined(separator: "; "))")
        default:
            return nil
        }
    }

    @discardableResult
    func startCalibration(
        approvalId: String, profileId: String, ttlS: UInt64,
        diagnosticSha256: String = CanonicalCalibrationDiagnostic.sha256
    ) async -> ActionResult {
        let request = PublicIpcRequest.startCalibration(
            StartCalibrationRequest(
                approval_id: approvalId, profile_id: profileId, ttl_s: ttlS,
                diagnostic_sha256: diagnosticSha256))
        return await control(
            request, needsApproval: true, timeout: 60.0, keepKeyOnUnknownResult: true
        ) { payload in
            admissionResult(payload, isCalibration: true, approvalId: approvalId, profileId: profileId)
        }
    }

    @discardableResult
    func requestRuntime(_ request: RuntimeLeaseRequest) async -> ActionResult {
        await control(
            .requestRuntime(request), needsApproval: false, timeout: 60.0, keepKeyOnUnknownResult: true
        ) { payload in
            admissionResult(
                payload, isCalibration: false, approvalId: request.approval_id,
                profileId: request.profile_id)
        }
    }

    @discardableResult
    func connectRuntime(leaseId: String) async -> ActionResult {
        await control(
            .connectRuntime(ConnectRuntimeRequest(lease_id: leaseId)),
            needsApproval: false, timeout: 30.0
        ) { payload in
            guard case .connectionReady(let connection) = payload else { return nil }
            activeConnectionsByLeaseId[leaseId] = connection
            return ActionResult(ok: true, message: "Connected \(leaseId)")
        }
    }

    static func accountProblems(
        _ request: AccountUpsertRequest, replacing original: AccountProfileView?, in snapshot: CockpitSnapshot?
    ) -> [String] {
        guard let snapshot, snapshot.daemonConnected else { return ["Reconnect to the daemon before you save."] }
        let accounts = snapshot.accounts
        let existing = accounts.first { $0.id == request.profile_id }?.profile
        if let original {
            guard existing == original else { return ["The profile changed. Reopen the account editor."] }
        } else if existing != nil {
            return ["This profile ID already exists. Select Edit to change the account."]
        }
        if accounts.contains(where: {
            $0.id != request.profile_id && $0.profile.shortCode.caseInsensitiveCompare(request.short_code) == .orderedSame
        }) {
            return ["Another profile uses this short code."]
        }
        return SafetyEngine.accountFormProblems(request)
    }

    @discardableResult
    func upsertAccount(
        _ request: AccountUpsertRequest, replacing original: AccountProfileView? = nil
    ) async -> ActionResult {
        await control(.upsertAccount(request), needsApproval: true, timeout: 10.0, validate: {
            // The hidden panel stops taking snapshots. Never authorize an edit from its copy.
            guard self.isPanelVisible else { return "Reopen the panel and review the account." }
            return Self.accountProblems(request, replacing: original, in: self.latestSnapshot).first
        }) { payload in
            if case .snapshot(let snap) = payload {
                applyPushSnapshot(snap)
                return ActionResult(ok: true, message: "Saved account \(request.profile_id)")
            }
            return acknowledged(payload)
        }
    }

    @discardableResult
    func clearReconciliation(note: String) async -> ActionResult {
        await control(
            .clearReconciliation(ClearReconciliationRequest(note: note)),
            needsApproval: true, timeout: 10.0, read: acknowledged)
    }

    @discardableResult
    func confirmAmbiguousAbsent(leaseId: String, note: String) async -> ActionResult {
        await control(
            .confirmAmbiguousAbsent(ConfirmAmbiguousAbsentRequest(lease_id: leaseId, note: note)),
            needsApproval: true, timeout: 10.0, read: acknowledged)
    }

    @discardableResult
    func clearUnresolvedHold(settlementId: String, note: String) async -> ActionResult {
        await control(
            .clearUnresolvedHold(ClearUnresolvedHoldRequest(settlement_id: settlementId, note: note)),
            needsApproval: true, timeout: 10.0, read: acknowledged)
    }

    @discardableResult
    func refreshGceStatus() async -> GceStatusView? {
        guard isPanelVisible, latestDaemonConnected else { return nil }
        let epoch = gceConnectionEpoch
        if inFlightGceRefresh == nil {
            // Publish inside the shared task so each caller sees the same committed status.
            inFlightGceRefresh = Task { [weak self, client = ipcClient] in
                guard !Task.isCancelled else { return nil }
                let key = "gce-status-\(UUID().uuidString.lowercased())"
                let response = try? await callDaemon {
                    try client.sendCommandV4(.getGceStatus, idempotencyKey: key, timeoutSec: 5.0)
                }
                guard let self, epoch == gceConnectionEpoch, !Task.isCancelled else { return nil }
                inFlightGceRefresh = nil
                guard let response, response.ok, case .gceStatus(let status) = response.payload else {
                    gceStatus = nil
                    gceStatusUnavailable = true
                    return nil
                }
                gceStatus = status
                gceStatusUnavailable = false
                if let snap = latestSnapshot {
                    stopAlerts.ingest(snap, gceLeases: status.gce_leases)
                    publishStopAlert()
                }
                return status
            }
        }
        let result = await inFlightGceRefresh?.value
        return epoch == gceConnectionEpoch ? result : nil
    }

    @discardableResult
    func approveGceBuild(_ request: GceApprovalRequest) async -> ActionResult {
        let res = await control(.approveGceBuild(request), needsApproval: true, timeout: 10.0) { payload in
            guard case .gceApprovalIssued(let approval) = payload else { return nil }
            return ActionResult(ok: true, message: "Approved GCE build \(approval.approval_id)")
        }
        invalidateGceStatus()
        _ = await refreshGceStatus()
        return res
    }

    @discardableResult
    func requestGceBuild(_ request: GceLeaseRequest) async -> ActionResult {
        let res = await control(
            .requestGceBuild(request), needsApproval: false, timeout: 30.0, keepKeyOnUnknownResult: true
        ) { payload in
            switch payload {
            case .gceBuildAdmitted(let leaseId, _):
                return ActionResult(ok: true, message: "Admitted GCE build \(leaseId)")
            case .gceBuildRejected:
                return ActionResult(ok: false, message: "GCE build rejected by policy")
            default:
                return nil
            }
        }
        invalidateGceStatus()
        _ = await refreshGceStatus()
        return res
    }

    @discardableResult
    func stopGceBuilds(leaseIds: [String], reason: String) async -> ActionResult {
        let ids = leaseIds.sorted()
        guard !ids.isEmpty else {
            return ActionResult(ok: false, message: "No GCE lease selected.")
        }
        let client = ipcClient
        let req = PublicIpcRequest.stopGceBuilds(StopGceBuildsRequest(lease_ids: ids, reason: reason))
        let key = retryKeys.key(for: req)
        do {
            let resp = try await callDaemon {
                try client.sendCommandV4(req, idempotencyKey: key, timeoutSec: 10.0)
            }
            retryKeys.settle(req)
            let result: ActionResult
            switch resp.payload {
            case .stopAccepted(let outcome, let affected, _) where resp.ok:
                invalidateGceStatus()
                stopAlerts.recordAccepted(leaseIds: ids, stopsAll: false)
                result = ActionResult(ok: true, message: "\(outcome.label): \(affected.count) GCE lease(s)")
            case .error(let code, let message):
                invalidateGceStatus()
                stopAlerts.recordFailure(
                    leaseIds: ids, stopsAll: false,
                    message: "GCE stop refused for \(ids.joined(separator: ", ")). \(code): \(message)")
                result = ActionResult(ok: false, message: Self.describe(code: code, message: message))
            default:
                invalidateGceStatus()
                stopAlerts.recordFailure(
                    leaseIds: ids, stopsAll: false,
                    message: "GCE stop result unknown for \(ids.joined(separator: ", ")): unexpected reply.")
                result = ActionResult(ok: false, message: "The daemon sent an unexpected reply.")
            }
            publishStopAlert()
            _ = await refreshGceStatus()
            return finish(result)
        } catch {
            let msg = "GCE stop result unknown for \(ids.joined(separator: ", ")): \(error.localizedDescription). Check GCE status before retrying."
            invalidateGceStatus()
            stopAlerts.recordFailure(leaseIds: ids, stopsAll: false, message: msg)
            publishStopAlert()
            await refreshGceStatus()
            return finish(ActionResult(ok: false, message: msg))
        }
    }

    func startDaemon() {
        showBanner("Starting ultra-daemon…")
        Task {
            let res = await Task.detached(priority: .userInitiated) {
                LaunchAgentController.startDaemon()
            }.value
            showBanner(res.message)
        }
    }

    func restartDaemon() {
        showBanner("Restarting ultra-daemon…")
        Task {
            let res = await Task.detached(priority: .userInitiated) {
                LaunchAgentController.restartDaemon()
            }.value
            showBanner(res.message)
        }
    }

    func openDaemonLog() {
        if !LaunchAgentController.openDaemonLog() {
            showBanner("Daemon log file not found yet")
        }
    }

    private func showBanner(_ message: String) {
        statusBanner = message
        Task {
            try? await Task.sleep(nanoseconds: 3_500_000_000)
            if self.statusBanner == message {
                self.statusBanner = nil
            }
        }
    }
}
