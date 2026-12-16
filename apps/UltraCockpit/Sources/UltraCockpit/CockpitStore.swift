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

    var statusBanner: String?
    var isBusyAction: Bool = false
    var selectedAccountId: String? {
        didSet {
            if oldValue != selectedAccountId {
                UserDefaults.standard.set(selectedAccountId ?? "", forKey: "ultraCockpit.selectedAccountId")
                if hasVisibleSurface {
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
    var isPopoverOpen: Bool = false {
        didSet {
            currentWallS = Int64(Date().timeIntervalSince1970)
            if isPopoverOpen {
                syncHudPropertiesFromLatest()
            }
            updateTickTimer()
        }
    }

    var isControlCentreOpen: Bool = false {
        didSet {
            currentWallS = Int64(Date().timeIntervalSince1970)
            if isControlCentreOpen { syncHudPropertiesFromLatest() }
            updateTickTimer()
        }
    }
    var hasVisibleSurface: Bool { SurfaceTickerState.hasVisibleSurface(popover: isPopoverOpen, controlCentre: isControlCentreOpen) }

    // MARK: - Background Push State (Ignored by SwiftUI while HUD is closed)

    @ObservationIgnored private var lastDaemonInstanceId: UInt64?
    @ObservationIgnored private var latestSnapshot: CockpitSnapshot?
    @ObservationIgnored private var latestShmFallback: ShmStatus?
    @ObservationIgnored private var latestDaemonConnected: Bool = false
    @ObservationIgnored private var latestDisconnectReason: String?
    @ObservationIgnored private var currentWallS: Int64
    @ObservationIgnored private var lastEmittedMenuBar: MenuBarPresentation?

    @ObservationIgnored var onMenuBarChanged: ((MenuBarPresentation) -> Void)?
    @ObservationIgnored var onPinnedChanged: ((Bool) -> Void)?

    @ObservationIgnored private let socketPath: String
    @ObservationIgnored private let shmClient: StatusShmClient
    @ObservationIgnored private let ipcClient: UnixIpcClient
    @ObservationIgnored private var subscriber: UnixPushSubscriber?
    @ObservationIgnored private var tickTimer: Timer?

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
            ?? snapshot?.accounts.first { $0.profile.profileId == id }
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

        let sub = UnixPushSubscriber(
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
            nowWallS: currentWallS
        )
    }

    var hasLiveCooldown: Bool {
        guard let snap = latestSnapshot, latestDaemonConnected else { return false }
        if let rem = SafetyEngine.remainingCooldownS(snapshot: snap, nowWallS: currentWallS), rem > 0 {
            return true
        }
        return false
    }

    // MARK: - Push & Timer Lifecycle

    private func refreshShm() {
        latestShmFallback = shmClient.readConsistent()
        if let id = latestShmFallback?.daemonInstanceId, id != 0 {
            if DaemonInstanceTracker.changed(previous: lastDaemonInstanceId, current: id) {
                latestSnapshot = nil
                snapshot = nil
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

        if hasVisibleSurface {
            syncHudPropertiesFromLatest()
        }
        updateTickTimer()
        emitMenuBarIfChanged()
    }

    private func handleDisconnected(reason: String?) {
        latestDaemonConnected = false
        latestDisconnectReason = reason
        currentWallS = Int64(Date().timeIntervalSince1970)
        refreshShm()

        if hasVisibleSurface {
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

        let nextAccounts = (latestSnapshot?.accounts ?? [])
            .filter { $0.profile.enabled }
            .sorted { $0.profile.displayOrder < $1.profile.displayOrder }
        if enabledAccounts != nextAccounts {
            enabledAccounts = nextAccounts
        }
        if let selId = selectedAccountId,
           !nextAccounts.isEmpty,
           !nextAccounts.contains(where: { $0.profile.profileId == selId })
        {
            selectedAccountId = nil
        }
        let activeAcct = selectedAccountId.flatMap { id in
            nextAccounts.first { $0.profile.profileId == id }
        }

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
                let mon = acct.monitor ?? acct.colabApi?.monitor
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
        let activeAcct = selectedAccountId.flatMap { id in
            enabledAccounts.first { $0.profile.profileId == id }
        }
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
        if agyScopeTag != nextAgyTag { agyScopeTag = nextAgyTag }
        if inactiveAgySummary != nextInactiveSummary { inactiveAgySummary = nextInactiveSummary }

        let nextAge: UInt64
        let nextCooldown: UInt64?
        if let snap = latestSnapshot, latestDaemonConnected && snap.daemonConnected {
            nextAge = SafetyEngine.effectiveLedgerAgeS(snapshot: snap, nowWallS: currentWallS)
            nextCooldown = SafetyEngine.remainingCooldownS(snapshot: snap, nowWallS: currentWallS)
        } else {
            nextAge = latestSnapshot.map {
                SafetyEngine.effectiveLedgerAgeS(snapshot: $0, nowWallS: currentWallS)
            } ?? 0
            nextCooldown = nil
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
        let shouldRun = hasVisibleSurface
        if shouldRun && tickTimer == nil {
            let timer = Timer(timeInterval: 1.0, repeats: true) { [weak self] _ in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.currentWallS = Int64(Date().timeIntervalSince1970)
                    if self.hasVisibleSurface {
                        self.syncTimeDerivedHudProperties()
                    }
                    if !self.hasVisibleSurface {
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

    // MARK: - Operator Actions

    func syncTelemetry(colabOnly: Bool = false) {
        guard !isBusyAction else { return }
        isBusyAction = true
        let scopedAccount = colabOnly ? selectedAccount : nil
        let request: IpcRequest
        if let acct = scopedAccount {
            showBanner("Checking \(acct.profile.alias) Colab…")
            request = .refreshColabAccount(profileId: acct.profile.profileId)
        } else {
            showBanner(colabOnly ? "Checking all Colab accounts…" : "Telemetry check…")
            request = colabOnly ? .refreshColab : .syncTelemetryWait
        }
        let client = ipcClient
        Task {
            do {
                let resp = try await Task.detached(priority: .userInitiated) {
                    try client.sendCommand(request, timeoutSec: 25.0)
                }.value
                isBusyAction = false
                if resp.ok, case .snapshot(let snap) = resp.payload {
                    applyPushSnapshot(snap)
                    if let acct = scopedAccount,
                       let updated = snap.accounts.first(where: { $0.profile.profileId == acct.profile.profileId }),
                       let mon = updated.monitor ?? updated.colabApi?.monitor
                    {
                        showBanner("\(acct.profile.shortCode) · \(mon.connection(at: currentWallS, connected: latestDaemonConnected))")
                    } else if snap.accounts.filter({ $0.profile.enabled }).count > 1 {
                        let fresh = snap.accounts.filter {
                            $0.profile.enabled
                                && $0.duplicateOfProfileId == nil
                                && ($0.monitor ?? $0.colabApi?.monitor)?.current(at: currentWallS, connected: latestDaemonConnected) != nil
                        }.count
                        showBanner("Synced \(fresh)/\(snap.accounts.filter(\.profile.enabled).count) accounts")
                    } else {
                        showBanner(snap.colabApi?.monitor?.connection(at: currentWallS, connected: latestDaemonConnected) ?? "Colab data unavailable")
                    }
                } else if case .error(_, let msg) = resp.payload {
                    showBanner("Sync failed: \(msg)")
                } else {
                    showBanner("No new snapshot")
                }
            } catch {
                isBusyAction = false
                showBanner("Sync unavailable: \(error.localizedDescription)")
            }
        }
    }

    func setActiveAgyAccount(profileId: String) {
        guard !isBusyAction else { return }
        isBusyAction = true
        let alias = enabledAccounts.first(where: { $0.profile.profileId == profileId })?.profile.alias ?? profileId
        showBanner("Tagging live agy to \(alias)…")
        let client = ipcClient
        Task {
            do {
                let resp = try await Task.detached(priority: .userInitiated) {
                    try client.sendCommand(.setActiveAgyAccount(profileId: profileId), timeoutSec: 10.0)
                }.value
                isBusyAction = false
                if resp.ok, case .snapshot(let snap) = resp.payload {
                    applyPushSnapshot(snap)
                    showBanner("Live agy polling tagged to \(alias)")
                } else if case .error(_, let msg) = resp.payload {
                    showBanner("Switch failed: \(msg)")
                }
            } catch {
                isBusyAction = false
                showBanner("Switch unavailable: \(error.localizedDescription)")
            }
        }
    }

    func runProbes() {
        guard !isBusyAction else { return }
        isBusyAction = true
        showBanner("Running G9/G10/G12 & Mac doctor probes…")
        let client = ipcClient
        Task {
            do {
                let resp = try await Task.detached(priority: .userInitiated) {
                    try client.sendCommand(.runLocalProbes, timeoutSec: 15.0)
                }.value
                isBusyAction = false
                if resp.ok, case .snapshot(let snap) = resp.payload {
                    applyPushSnapshot(snap)
                    showBanner("Probes updated")
                } else if case .error(_, let msg) = resp.payload {
                    showBanner("Probes failed: \(msg)")
                }
            } catch {
                isBusyAction = false
                showBanner("Probe error: \(error.localizedDescription)")
            }
        }
    }

    func runDoctor() {
        guard !isBusyAction else { return }
        isBusyAction = true
        showBanner("Running read-only host doctor…")
        let client = ipcClient
        Task {
            do {
                let resp = try await Task.detached(priority: .userInitiated) {
                    try client.sendCommand(.runDoctor, timeoutSec: 10.0)
                }.value
                isBusyAction = false
                if resp.ok, case .snapshot(let snap) = resp.payload {
                    applyPushSnapshot(snap)
                    showBanner(snap.doctor.allPassed ? "Host doctor: PASS" : "Host doctor: attention needed")
                } else if case .error(_, let msg) = resp.payload {
                    showBanner("Doctor error: \(msg)")
                }
            } catch {
                isBusyAction = false
                showBanner("Doctor failed: \(error.localizedDescription)")
            }
        }
    }

    func recordBalance(cuText: String, oldestAgeDays: UInt16 = 0) -> Bool {
        let cleaned = cuText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let cu = Double(cleaned), cu.isFinite, cu >= 0,
              let mcu = Int64(exactly: (cu * 1_000.0).rounded()) else {
            showBanner("Enter a finite non-negative CU balance")
            return false
        }
        let now = Int64(Date().timeIntervalSince1970)
        let targetId = selectedAccount?.profile.profileId
        let targetLabel = selectedAccount?.profile.shortCode
        let client = ipcClient
        isBusyAction = true
        showBanner("Recording \(CockpitFormatters.cuShort(mcu)) CU balance…")
        Task {
            do {
                let resp = try await Task.detached(priority: .userInitiated) {
                    try client.sendCommand(
                        .recordBalanceRefresh(
                            accountId: targetId,
                            balanceMcu: mcu,
                            observedWallS: now,
                            oldestTrancheAgeDays: oldestAgeDays
                        ),
                        timeoutSec: 5.0
                    )
                }.value
                isBusyAction = false
                if resp.ok {
                    let prefix = targetLabel.map { "\($0) manual" } ?? "Manual entry"
                    showBanner("\(prefix) saved · \(ColabMonitor.units(mcu)) CU")
                } else if case .error(_, let msg) = resp.payload {
                    showBanner("Record failed: \(msg)")
                }
            } catch {
                isBusyAction = false
                showBanner("Record failed: \(error.localizedDescription)")
            }
        }
        return true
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
