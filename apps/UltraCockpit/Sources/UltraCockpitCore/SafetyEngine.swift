import Foundation

public struct EffectiveAdmission: Equatable, Sendable {
    public let state: AdmissionBannerState
    public let reason: String
    public let effectiveLedgerAgeS: UInt64
    public let missingRelease: Bool
    public let completeChecks: Bool
}

public struct FrozenKillTarget: Equatable, Sendable {
    public let leaseIds: [String]
    public let summaryLines: [String]
    public let targetFingerprint: String
}

public enum KillFlowState: Equatable, Sendable {
    case normal
    case confirmTarget(FrozenKillTarget)
    case invalidated(reason: String)
    case requestSent(targetCount: Int)
    case outcome(outcome: KillOutcome, detail: String)
}

public enum SemanticTone: String, Equatable, Sendable {
    case neutral   // Healthy idle
    case muted     // Offline / outlined
    case active    // Cobalt blue: burning safely inside ceiling
    case warning   // Amber: hold / cooldown / pending record / recon
    case critical  // Red: blocked / violation / over-limit / gate failure
}

public struct MenuBarPresentation: Equatable, Sendable {
    public let brandLabel: String
    public let text: String
    public let tone: SemanticTone
    public let outlinedDot: Bool
    public let layoutSignature: String

    public init(
        brandLabel: String = "ULTRA",
        text: String,
        tone: SemanticTone,
        outlinedDot: Bool,
        layoutSignature: String
    ) {
        self.brandLabel = brandLabel
        self.text = text
        self.tone = tone
        self.outlinedDot = outlinedDot
        self.layoutSignature = layoutSignature
    }
}

public struct HudHeaderStatus: Equatable, Sendable {
    public let badge: String
    public let tone: SemanticTone
    public let outlinedDot: Bool
    public let headlineMeta: String
    public let subline: String
    public let syncFreshnessLabel: String
}

public struct AgyHeadlineQuota: Equatable, Sendable {
    public let remainingPct: UInt8
    public let windowBadge: String  // "7d", "5h", or ""
    public let isWeekly: Bool

    public init(remainingPct: UInt8, windowBadge: String, isWeekly: Bool) {
        self.remainingPct = remainingPct
        self.windowBadge = windowBadge
        self.isWeekly = isWeekly
    }
}

public enum SafetyEngine {
    public static let maxBalanceAgeS: UInt64 = 900
    public static let requiredGateIds: [String] = (1...12).map { "G\($0)" }

    public static func effectiveLedgerAgeS(
        snapshot: CockpitSnapshot,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> UInt64 {
        let elapsed = nowWallS > snapshot.capturedWallS
            ? UInt64(nowWallS - snapshot.capturedWallS)
            : 0
        return snapshot.ledgerAgeS.saturatingAdd(elapsed)
    }

    public static func remainingCooldownS(
        snapshot: CockpitSnapshot,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> UInt64? {
        guard let raw = snapshot.settlement.cooldownRemainingS else { return nil }
        let elapsed = nowWallS > snapshot.capturedWallS
            ? UInt64(nowWallS - snapshot.capturedWallS)
            : 0
        if raw <= elapsed {
            return 0
        }
        return raw - elapsed
    }

    public static func hasCompletePassedGates(_ snapshot: CockpitSnapshot) -> Bool {
        var passed = Set<String>()
        for g in snapshot.gates where g.status == .pass {
            passed.insert(g.gateId)
        }
        return requiredGateIds.allSatisfy { passed.contains($0) }
    }

    /// Conservative UI admission evaluator matching `ultra-tui`'s `AppState::admission()`.
    /// Never displays `ALLOW` when daemon is offline, balance is unrecorded/stale,
    /// release time is missing, cooldown is active, or any gate/socket check is incomplete.
    public static func evaluateAdmission(
        snapshot: CockpitSnapshot?,
        daemonConnected: Bool,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> EffectiveAdmission {
        guard daemonConnected, let s = snapshot, s.daemonConnected else {
            return EffectiveAdmission(
                state: .blocked,
                reason: "Daemon offline. Reconnect or start daemon.",
                effectiveLedgerAgeS: snapshot.map { effectiveLedgerAgeS(snapshot: $0, nowWallS: nowWallS) } ?? 0,
                missingRelease: false,
                completeChecks: false
            )
        }

        let ageS = effectiveLedgerAgeS(snapshot: s, nowWallS: nowWallS)
        let missingRelease = s.activeLeases.contains { lease in
            !lease.state.potentiallyBurning && lease.releaseConfirmedWallS == nil
        }
        let completeChecks = hasCompletePassedGates(s)

        if missingRelease {
            return EffectiveAdmission(
                state: .hold,
                reason: "Missing provider release time",
                effectiveLedgerAgeS: ageS,
                missingRelease: true,
                completeChecks: completeChecks
            )
        }

        if s.admissionState == .allow {
            if s.combinedRateMcuH > s.maxCombinedRateMcuH
                || s.allowances.colabAvailableMcu <= s.allowances.colabFloorMcu
            {
                return EffectiveAdmission(
                    state: .blocked,
                    reason: "Check the rate and reserve floor.",
                    effectiveLedgerAgeS: ageS,
                    missingRelease: false,
                    completeChecks: completeChecks
                )
            }
            if !s.allowances.colabBalanceRecorded {
                return EffectiveAdmission(
                    state: .hold,
                    reason: "No Colab balance on record.",
                    effectiveLedgerAgeS: ageS,
                    missingRelease: false,
                    completeChecks: completeChecks
                )
            }
            if ageS > maxBalanceAgeS {
                return EffectiveAdmission(
                    state: .hold,
                    reason: "Refresh the stale balance.",
                    effectiveLedgerAgeS: ageS,
                    missingRelease: false,
                    completeChecks: completeChecks
                )
            }
            if s.settlement.awaitingBalanceRefresh
                || s.settlement.cooldownRemainingS != nil
                || s.reconciliationPending
                || s.activeLeases.contains(where: { $0.state.blocksNewAdmission })
            {
                return EffectiveAdmission(
                    state: .hold,
                    reason: "Settlement / provider cooldown active.",
                    effectiveLedgerAgeS: ageS,
                    missingRelease: false,
                    completeChecks: completeChecks
                )
            }
            if s.colabSocketEvidence != .pass
                || !completeChecks
                || s.gates.contains(where: { $0.status != .pass })
            {
                return EffectiveAdmission(
                    state: .blocked,
                    reason: "Check gates G1–G12 and socket status.",
                    effectiveLedgerAgeS: ageS,
                    missingRelease: false,
                    completeChecks: completeChecks
                )
            }
        }

        return EffectiveAdmission(
            state: s.admissionState,
            reason: s.admissionReason,
            effectiveLedgerAgeS: ageS,
            missingRelease: false,
            completeChecks: completeChecks
        )
    }

    // MARK: - Frozen Two-Step Emergency Stop

    public static func computeTargetFingerprint(snapshot: CockpitSnapshot) -> String {
        snapshot.activeLeases
            .filter { $0.state.potentiallyBurning }
            .map {
                "\($0.leaseId):\($0.ownerId):\($0.jobLabel):\($0.accelerator.rawValue):\($0.lane.rawValue):\($0.state.rawValue):\($0.rateMaxMcuH)"
            }
            .sorted()
            .joined(separator: "|")
    }

    public static func armStop(snapshot: CockpitSnapshot, targetLeaseId: String? = nil) -> KillFlowState {
        let burning = snapshot.activeLeases.filter { $0.state.potentiallyBurning }
        let selected: [LeaseView]
        if let targetLeaseId {
            selected = burning.filter { $0.leaseId == targetLeaseId }
        } else {
            selected = burning
        }
        guard !selected.isEmpty else {
            return .invalidated(reason: "No burning leases to stop.")
        }
        let ids = selected.map { $0.leaseId }
        let lines = selected.map { lease in
            "\(lease.accelerator.shortName) · \(lease.ownerId) / \(lease.jobLabel) (\(CockpitFormatters.cuRate(lease.rateMaxMcuH)))"
        }
        return .confirmTarget(
            FrozenKillTarget(
                leaseIds: ids,
                summaryLines: lines,
                targetFingerprint: computeTargetFingerprint(snapshot: snapshot)
            )
        )
    }

    public static func reconcileKillFlow(
        current: KillFlowState,
        with nextSnapshot: CockpitSnapshot,
        daemonConnected: Bool
    ) -> KillFlowState {
        guard case .confirmTarget(let frozen) = current else {
            return current
        }
        if !daemonConnected || !nextSnapshot.daemonConnected {
            return .invalidated(reason: "Lost daemon connection before confirmation.")
        }
        let currentBurningIds = Set(
            nextSnapshot.activeLeases
                .filter { $0.state.potentiallyBurning }
                .map { $0.leaseId }
        )
        let missing = frozen.leaseIds.contains { !currentBurningIds.contains($0) }
        if missing || computeTargetFingerprint(snapshot: nextSnapshot) != frozen.targetFingerprint {
            return .invalidated(reason: "Active lanes changed. Review targets before stopping.")
        }
        return current
    }

    // MARK: - Agy Quota Parsing

    /// Primary headline quota (Option 1A): Gemini Weekly (7d) overall allowance by default,
    /// switching to 5h burst only when the 5-hour window drops below the weekly remaining %.
    public static func primaryAgyHeadlineQuota(snapshot: CockpitSnapshot) -> AgyHeadlineQuota? {
        primaryAgyHeadlineQuota(
            agyQuota: snapshot.agyQuota,
            fallbackLabel: snapshot.allowances.codingWindowLabel
        )
    }

    public static func primaryAgyHeadlineQuota(
        agyQuota: AgyQuotaView?,
        fallbackLabel: String = ""
    ) -> AgyHeadlineQuota? {
        if let q = agyQuota, q.ok, !q.buckets.isEmpty {
            let geminiWeekly = q.buckets.first {
                let w = $0.window.lowercased()
                return $0.group.localizedCaseInsensitiveContains("gemini") && (w == "weekly" || w == "7d")
            }
            let gemini5h = q.buckets.first {
                $0.group.localizedCaseInsensitiveContains("gemini") && $0.window.lowercased() == "5h"
            }

            if let gw = geminiWeekly, let g5 = gemini5h {
                if g5.remainingPct < gw.remainingPct {
                    return AgyHeadlineQuota(remainingPct: g5.remainingPct, windowBadge: "5h", isWeekly: false)
                }
                return AgyHeadlineQuota(remainingPct: gw.remainingPct, windowBadge: "7d", isWeekly: true)
            }
            if let gw = geminiWeekly {
                return AgyHeadlineQuota(remainingPct: gw.remainingPct, windowBadge: "7d", isWeekly: true)
            }
            if let anyWeekly = q.buckets.first(where: {
                let w = $0.window.lowercased()
                return w == "weekly" || w == "7d"
            }) {
                return AgyHeadlineQuota(remainingPct: anyWeekly.remainingPct, windowBadge: "7d", isWeekly: true)
            }
            if let g5 = gemini5h {
                return AgyHeadlineQuota(remainingPct: g5.remainingPct, windowBadge: "5h", isWeekly: false)
            }
            if let any5h = q.buckets.first(where: { $0.window.lowercased() == "5h" }) {
                return AgyHeadlineQuota(remainingPct: any5h.remainingPct, windowBadge: "5h", isWeekly: false)
            }
            return q.buckets.map { $0.remainingPct }.min().map {
                AgyHeadlineQuota(remainingPct: $0, windowBadge: "", isWeekly: false)
            }
        }

        let label = fallbackLabel
        let pct7d = parseWindowPct(in: label, tag: "7d")
        let pct5h = parseWindowPct(in: label, tag: "5h")
        if let p7 = pct7d, let p5 = pct5h {
            if p5 < p7 {
                return AgyHeadlineQuota(remainingPct: p5, windowBadge: "5h", isWeekly: false)
            }
            return AgyHeadlineQuota(remainingPct: p7, windowBadge: "7d", isWeekly: true)
        }
        if let p7 = pct7d {
            return AgyHeadlineQuota(remainingPct: p7, windowBadge: "7d", isWeekly: true)
        }
        if let p5 = pct5h {
            return AgyHeadlineQuota(remainingPct: p5, windowBadge: "5h", isWeekly: false)
        }
        return nil
    }

    public static func primaryAgyFiveHourPct(snapshot: CockpitSnapshot) -> UInt8? {
        if let q = snapshot.agyQuota, q.ok, !q.buckets.isEmpty {
            if let gem5h = q.buckets.first(where: {
                $0.group.localizedCaseInsensitiveContains("gemini") && $0.window == "5h"
            }) {
                return gem5h.remainingPct
            }
            if let any5h = q.buckets.first(where: { $0.window == "5h" }) {
                return any5h.remainingPct
            }
            return q.buckets.map { $0.remainingPct }.min()
        }
        return parseWindowPct(in: snapshot.allowances.codingWindowLabel, tag: "5h")
    }

    private static func parseWindowPct(in label: String, tag: String) -> UInt8? {
        let utf8 = Array(label.utf8)
        let tagBytes = Array(tag.lowercased().utf8)
        guard !tagBytes.isEmpty else { return nil }

        func toLowerAscii(_ b: UInt8) -> UInt8 {
            (b >= UInt8(ascii: "A") && b <= UInt8(ascii: "Z")) ? (b + 32) : b
        }

        var idx = 0
        while idx < utf8.count {
            if utf8[idx] == UInt8(ascii: "%") {
                var dStart = idx
                var digitCount = 0
                while dStart > 0 && digitCount < 3 {
                    let prev = dStart - 1
                    let b = utf8[prev]
                    if b >= UInt8(ascii: "0") && b <= UInt8(ascii: "9") {
                        dStart = prev
                        digitCount += 1
                    } else {
                        break
                    }
                }
                if digitCount > 0 {
                    var afterPct = idx + 1
                    while afterPct < utf8.count
                        && (utf8[afterPct] == UInt8(ascii: " ") || utf8[afterPct] == UInt8(ascii: "\t"))
                    {
                        afterPct += 1
                    }
                    if afterPct + tagBytes.count <= utf8.count {
                        var matches = true
                        for j in 0..<tagBytes.count {
                            if toLowerAscii(utf8[afterPct + j]) != tagBytes[j] {
                                matches = false
                                break
                            }
                        }
                        if matches {
                            var acc = 0
                            for cur in dStart..<idx {
                                acc = acc * 10 + Int(utf8[cur] - UInt8(ascii: "0"))
                            }
                            if acc <= 100 {
                                return UInt8(acc)
                            }
                        }
                    }
                }
            }
            idx += 1
        }
        return nil
    }

    // MARK: - HUD Header Two-Tier Status (Option 2A)

    public static func deriveHudHeader(
        snapshot: CockpitSnapshot?,
        daemonConnected: Bool,
        selectedAccountId: String? = nil,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> HudHeaderStatus {
        guard daemonConnected, let snap = snapshot, snap.daemonConnected else {
            return HudHeaderStatus(
                badge: "OFFLINE",
                tone: .muted,
                outlinedDot: true,
                headlineMeta: "",
                subline: "ultra-daemon is not running",
                syncFreshnessLabel: ""
            )
        }

        let syncAgeS: UInt64 = nowWallS > snap.capturedWallS ? UInt64(nowWallS - snap.capturedWallS) : 0
        let freshness = syncAgeS <= 15 ? "Synced" : "\(CockpitFormatters.ageShort(syncAgeS)) ago"
        let failedGates = snap.gates.filter { $0.status == .fail }
        let enabledAccounts = snap.accounts.filter { $0.profile.enabled }
        let selectedAccount = selectedAccountId.flatMap { id in
            snap.accounts.first { $0.profile.profileId == id }
        }
        let scopedLeases: [LeaseView]
        if let acct = selectedAccount {
            scopedLeases = snap.activeLeases.filter { $0.accountId == acct.profile.profileId }
        } else {
            scopedLeases = snap.activeLeases
        }
        let burning = scopedLeases.filter { $0.state.potentiallyBurning }
        let cooldown = remainingCooldownS(snapshot: snap, nowWallS: nowWallS) ?? 0
        let admission = evaluateAdmission(snapshot: snap, daemonConnected: true, nowWallS: nowWallS)
        let monitor = selectedAccount.map { $0.monitor ?? $0.colabApi?.monitor } ?? snap.colabApi?.monitor
        let current = monitor?.current(at: nowWallS, connected: true)

        let laneMeta: String
        if let acct = selectedAccount {
            if let acctMonitor = acct.monitor ?? acct.colabApi?.monitor {
                let acctCur = acctMonitor.current(at: nowWallS, connected: true)
                laneMeta = "\(acct.profile.shortCode) · \(acctCur?.assignmentLabel ?? "Assignments unknown")"
            } else if burning.isEmpty {
                laneMeta = "\(acct.profile.shortCode) · No Colab GPUs"
            } else {
                let unit = burning.count == 1 ? "lane" : "lanes"
                laneMeta = "\(acct.profile.shortCode) · \(burning.count) \(unit) · \(CockpitFormatters.cuRate(acct.combinedRateMcuH))"
            }
        } else if enabledAccounts.count >= 2 && enabledAccounts.contains(where: { ($0.monitor ?? $0.colabApi?.monitor) != nil }) {
            let readings = enabledAccounts.compactMap { acct -> AccountReading? in
                guard acct.duplicateOfProfileId == nil else { return nil }
                return (acct.monitor ?? acct.colabApi?.monitor)?.current(at: nowWallS, connected: true)
            }
            let totalAssign = readings.reduce(UInt32(0)) { $0 + $1.activeAssignments }
            let assignWord = totalAssign == 1 ? "1 assignment" : "\(totalAssign) assignments"
            laneMeta = "\(readings.count)/\(enabledAccounts.count) accts · \(assignWord)"
        } else if monitor != nil {
            laneMeta = current?.assignmentLabel ?? "Assignments unknown"
        } else if burning.isEmpty {
            laneMeta = "No Colab GPUs"
        } else {
            let unit = burning.count == 1 ? "lane" : "lanes"
            laneMeta = "\(burning.count) Colab \(unit) · \(CockpitFormatters.cuRate(snap.combinedRateMcuH))"
        }

        // Tier 1: Real Faults -> Red BLOCKED
        if snap.colabSocketEvidence == .violation {
            let detail = snap.colabSocketDetail.isEmpty ? "Colab socket violation detected" : snap.colabSocketDetail
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: detail,
                syncFreshnessLabel: freshness
            )
        }
        if let rateBreach = enabledAccounts.first(where: { $0.combinedRateMcuH > $0.maxCombinedRateMcuH }) {
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "\(rateBreach.profile.alias) rate \(CockpitFormatters.cuRate(rateBreach.combinedRateMcuH)) exceeds \(CockpitFormatters.cuRate(rateBreach.maxCombinedRateMcuH))",
                syncFreshnessLabel: freshness
            )
        }
        if snap.combinedRateMcuH > snap.maxCombinedRateMcuH {
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Combined rate \(CockpitFormatters.cuRate(snap.combinedRateMcuH)) exceeds \(CockpitFormatters.cuRate(snap.maxCombinedRateMcuH))",
                syncFreshnessLabel: freshness
            )
        }
        let accountsToCheckFloor = selectedAccount.map { [$0] } ?? enabledAccounts
        if let floorBreach = accountsToCheckFloor.first(where: { acct in
            guard acct.duplicateOfProfileId == nil else { return false }
            if let cur = (acct.monitor ?? acct.colabApi?.monitor)?.current(at: nowWallS, connected: true) {
                return cur.balanceMcu <= acct.colabFloorMcu
            }
            return acct.colabBalanceRecorded && acct.colabAvailableMcu <= acct.colabFloorMcu
        }) {
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "\(floorBreach.profile.alias) balance at/below \(CockpitFormatters.cuShort(floorBreach.colabFloorMcu)) CU reserve floor",
                syncFreshnessLabel: freshness
            )
        }
        if enabledAccounts.isEmpty
            && snap.allowances.colabBalanceRecorded
            && snap.allowances.colabAvailableMcu <= snap.allowances.colabFloorMcu
        {
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Colab balance at/below \(CockpitFormatters.cuShort(snap.allowances.colabFloorMcu)) CU reserve floor",
                syncFreshnessLabel: freshness
            )
        }
        if !snap.doctor.macLoopbackOk {
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Mac network security check failed — open Services",
                syncFreshnessLabel: freshness
            )
        }
        if let failedGate = failedGates.first {
            let info = CockpitFormatters.gatePlainInfo(failedGate.gateId)
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Check failed: \(info.title) — \(failedGate.evidenceSummary)",
                syncFreshnessLabel: freshness
            )
        }

        // Tier 2: Active Safety Holds -> Amber HOLD
        if let dupAcct = accountsToCheckFloor.first(where: { $0.duplicateOfProfileId != nil }) {
            return HudHeaderStatus(
                badge: "HOLD",
                tone: .warning,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "\(dupAcct.profile.alias) signed into same Google account — excluded from totals",
                syncFreshnessLabel: freshness
            )
        }
        if admission.missingRelease {
            return HudHeaderStatus(
                badge: "HOLD",
                tone: .warning,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Missing provider release timestamp",
                syncFreshnessLabel: freshness
            )
        }
        if snap.reconciliationPending {
            return HudHeaderStatus(
                badge: "HOLD",
                tone: .warning,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Reconciliation pending after sleep or reboot",
                syncFreshnessLabel: freshness
            )
        }
        if cooldown > 0 {
            return HudHeaderStatus(
                badge: "HOLD",
                tone: .warning,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "1,200 s settlement cooldown (\(CockpitFormatters.mmss(cooldown)))",
                syncFreshnessLabel: freshness
            )
        }
        if snap.settlement.awaitingBalanceRefresh {
            return HudHeaderStatus(
                badge: "HOLD",
                tone: .warning,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Settlement is unverified. The reservation stays in the ledger.",
                syncFreshnessLabel: freshness
            )
        }
        if snap.activeLeases.contains(where: { $0.state.blocksNewAdmission }) {
            return HudHeaderStatus(
                badge: "HOLD",
                tone: .warning,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Active lane in transitional stop/unknown state",
                syncFreshnessLabel: freshness
            )
        }

        if let acct = selectedAccount, let acctMonitor = acct.monitor ?? acct.colabApi?.monitor {
            let acctCur = acctMonitor.current(at: nowWallS, connected: true)
            let acctAge: String
            if let obs = acctCur?.observedWallS ?? acctMonitor.history.first?.observedWallS, nowWallS >= obs {
                acctAge = CockpitFormatters.ageShort(UInt64(nowWallS - obs))
            } else {
                acctAge = ""
            }
            return HudHeaderStatus(
                badge: "MONITOR",
                tone: acctCur != nil ? .neutral : .warning,
                outlinedDot: acctCur == nil,
                headlineMeta: laneMeta,
                subline: acctMonitor.connection(at: nowWallS, connected: true),
                syncFreshnessLabel: acctAge
            )
        }

        if enabledAccounts.count >= 2 && enabledAccounts.contains(where: { ($0.monitor ?? $0.colabApi?.monitor) != nil }) {
            let freshReadings = enabledAccounts.compactMap { acct -> AccountReading? in
                guard acct.duplicateOfProfileId == nil else { return nil }
                return (acct.monitor ?? acct.colabApi?.monitor)?.current(at: nowWallS, connected: true)
            }
            let anyFresh = !freshReadings.isEmpty
            let totalLiveRate = freshReadings.reduce(Int64(0)) { $0 + $1.rateMcuH }
            let headerTone: SemanticTone = anyFresh ? (totalLiveRate > 0 ? .active : .neutral) : .warning
            return HudHeaderStatus(
                badge: "MONITOR",
                tone: headerTone,
                outlinedDot: !anyFresh,
                headlineMeta: laneMeta,
                subline: snap.admissionReason,
                syncFreshnessLabel: freshness
            )
        }

        if let monitor {
            return HudHeaderStatus(
                badge: "MONITOR",
                tone: current != nil ? .neutral : .warning,
                outlinedDot: current == nil,
                headlineMeta: laneMeta,
                subline: snap.admissionReason,
                syncFreshnessLabel: monitor.history.isEmpty ? "" : CockpitFormatters.ageShort(admission.effectiveLedgerAgeS)
            )
        }

        // Tier 3: Active Burn -> Cobalt ACTIVE
        if !burning.isEmpty {
            let subline: String
            if burning.count == 1, let only = burning.first {
                subline = "\(only.accelerator.shortName) · \(only.ownerId) / \(only.jobLabel)"
            } else {
                subline = "Combined \(CockpitFormatters.cuRate(snap.combinedRateMcuH)) / \(CockpitFormatters.cuRate(snap.maxCombinedRateMcuH))"
            }
            return HudHeaderStatus(
                badge: "ACTIVE",
                tone: .active,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: subline,
                syncFreshnessLabel: freshness
            )
        }

        // Tier 4: Calm Idle -> Monochrome IDLE / READY
        var parts: [String] = []
        if !snap.localServices.isEmpty {
            let up = snap.localServices.filter { $0.ok }.count
            parts.append("\(up)/\(snap.localServices.count) local services up")
        }
        parts.append(snap.doctor.allPassed ? "Mac security OK" : "Mac doctor needs review")
        let subline = parts.joined(separator: " · ")

        if admission.state == .allow {
            return HudHeaderStatus(
                badge: "READY",
                tone: .neutral,
                outlinedDot: false,
                headlineMeta: "Colab & Mac cleared",
                subline: subline,
                syncFreshnessLabel: freshness
            )
        }
        return HudHeaderStatus(
            badge: "IDLE",
            tone: .neutral,
            outlinedDot: false,
            headlineMeta: "No Colab GPUs active",
            subline: subline,
            syncFreshnessLabel: freshness
        )
    }

    // MARK: - Menu Bar Presentation (Option 1A — Weekly Primary + Binding 5h Fallback)

    public static func deriveMenuBar(
        snapshot: CockpitSnapshot?,
        shmFallback: ShmStatus?,
        daemonConnected: Bool,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> MenuBarPresentation {
        if let snap = snapshot, daemonConnected && snap.daemonConnected {
            let admission = evaluateAdmission(snapshot: snap, daemonConnected: true, nowWallS: nowWallS)
            let burning = snap.activeLeases.filter { $0.state.potentiallyBurning }

            // State 1: Active compute burn (>0 potentially burning leases)
            if snap.colabApi?.monitor == nil && !burning.isEmpty {
                let rateText = CockpitFormatters.cuRate(snap.combinedRateMcuH)
                let label = burning.count > 1 ? "\(burning.count)× \(rateText)" : rateText
                let tone: SemanticTone
                if admission.state == .blocked || snap.combinedRateMcuH > snap.maxCombinedRateMcuH {
                    tone = .critical
                } else if admission.state == .hold {
                    tone = .warning
                } else {
                    tone = .active
                }
                return MenuBarPresentation(
                    text: label,
                    tone: tone,
                    outlinedDot: false,
                    layoutSignature: "active|\(label)|\(tone.rawValue)"
                )
            }

            // State 2: Active 1,200 s settlement cooldown
            if let rem = remainingCooldownS(snapshot: snap, nowWallS: nowWallS), rem > 0 {
                let text = "SET \(CockpitFormatters.mmss(rem))"
                return MenuBarPresentation(
                    text: text,
                    tone: .warning,
                    outlinedDot: false,
                    layoutSignature: "settle|\(text.count)"
                )
            }

            // State 3: Urgent hardware / safety / reconciliation alert
            let enabledAccounts = snap.accounts.filter { $0.profile.enabled }
            let hasFailedGate = snap.gates.contains { $0.status == .fail }
            let perAccountFloorBreach = enabledAccounts.contains { acct in
                guard acct.duplicateOfProfileId == nil else { return false }
                if let cur = (acct.monitor ?? acct.colabApi?.monitor)?.current(at: nowWallS, connected: true) {
                    return cur.balanceMcu <= acct.colabFloorMcu
                }
                return acct.colabBalanceRecorded && acct.colabAvailableMcu <= acct.colabFloorMcu
            }
            let perAccountRateBreach = enabledAccounts.contains {
                $0.combinedRateMcuH > $0.maxCombinedRateMcuH
            }
            let belowReserveFloor = perAccountFloorBreach || (
                enabledAccounts.isEmpty
                    && snap.allowances.colabBalanceRecorded
                    && snap.allowances.colabAvailableMcu <= snap.allowances.colabFloorMcu
            )
            if snap.colabSocketEvidence == .violation
                || !snap.doctor.macLoopbackOk
                || belowReserveFloor
                || perAccountRateBreach
            {
                return MenuBarPresentation(
                    text: "BLOCK",
                    tone: .critical,
                    outlinedDot: false,
                    layoutSignature: "block|fault"
                )
            }
            if snap.reconciliationPending {
                return MenuBarPresentation(
                    text: "RECON",
                    tone: .warning,
                    outlinedDot: false,
                    layoutSignature: "recon"
                )
            }
            if hasFailedGate {
                return MenuBarPresentation(
                    text: "FAIL",
                    tone: .critical,
                    outlinedDot: false,
                    layoutSignature: "fail|gate"
                )
            }

            // State 4: Idle & connected — Multi-Account Split (Decisions 1B + 6A) or Single-Account
            let hasActiveHold = admission.missingRelease
                || snap.settlement.awaitingBalanceRefresh
                || snap.activeLeases.contains(where: { $0.state.blocksNewAdmission })
            let dotTone: SemanticTone = hasActiveHold ? .warning : .neutral

            if enabledAccounts.count >= 2 {
                let ordered = enabledAccounts.sorted { $0.profile.displayOrder < $1.profile.displayOrder }
                var tokens: [String] = []
                var freshCount = 0
                var hasDuplicate = false
                var totalLiveRate: Int64 = 0
                var anyMonitor = false
                var anyHistory = false

                for acct in ordered {
                    let acctMonitor = acct.monitor ?? acct.colabApi?.monitor
                    if acctMonitor != nil {
                        anyMonitor = true
                    }
                    if acctMonitor?.history.isEmpty == false {
                        anyHistory = true
                    }
                    if acct.duplicateOfProfileId != nil {
                        tokens.append("DUP")
                        hasDuplicate = true
                    } else if let reading = acctMonitor?.current(at: nowWallS, connected: true) {
                        tokens.append(CockpitFormatters.cuCompactSplit(reading.balanceMcu))
                        freshCount += 1
                        totalLiveRate += reading.rateMcuH
                    } else if acctMonitor == nil && acct.colabBalanceRecorded {
                        tokens.append(CockpitFormatters.cuCompactSplit(acct.colabAvailableMcu))
                        freshCount += 1
                    } else {
                        tokens.append("—")
                    }
                }

                if freshCount > 0 {
                    if hasDuplicate {
                        let text = tokens.joined(separator: " + ")
                        return MenuBarPresentation(
                            text: text,
                            tone: .warning,
                            outlinedDot: false,
                            layoutSignature: "multi-dup|\(text)"
                        )
                    }
                    if totalLiveRate > 0 {
                        let text = CockpitFormatters.cuRate(totalLiveRate)
                        let burnTone: SemanticTone = hasActiveHold ? .warning : .active
                        return MenuBarPresentation(
                            text: text,
                            tone: burnTone,
                            outlinedDot: false,
                            layoutSignature: "multi-burn|\(text)|\(burnTone.rawValue)"
                        )
                    }
                    let text = "\(tokens.joined(separator: " + ")) CU"
                    return MenuBarPresentation(
                        text: text,
                        tone: dotTone,
                        outlinedDot: false,
                        layoutSignature: "multi-cu|\(text)|\(dotTone.rawValue)"
                    )
                }

                if anyMonitor {
                    let label = anyHistory ? "CU stale" : "CU —"
                    return MenuBarPresentation(
                        text: label,
                        tone: .warning,
                        outlinedDot: true,
                        layoutSignature: "multi|\(label)"
                    )
                }
            }

            if let monitor = snap.colabApi?.monitor {
                if let reading = monitor.current(at: nowWallS, connected: true) {
                    let text = "\(ColabMonitor.units(reading.balanceMcu)) CU"
                    return MenuBarPresentation(text: text, tone: dotTone, outlinedDot: false, layoutSignature: "monitor|\(text)")
                }
                let label = monitor.history.isEmpty ? "CU —" : "CU stale"
                return MenuBarPresentation(text: label, tone: .warning, outlinedDot: true, layoutSignature: label)
            }
            if snap.allowances.colabBalanceRecorded {
                let text = "\(CockpitFormatters.cuWholeOrTenth(snap.allowances.colabAvailableMcu)) CU"
                return MenuBarPresentation(
                    text: text,
                    tone: dotTone,
                    outlinedDot: false,
                    layoutSignature: "idle-cu|\(text)|\(dotTone.rawValue)"
                )
            } else {
                // Never display unrecorded 1,000 CU seed! Show GCP month spend + headline Agy quota %.
                let usdStr = CockpitFormatters.usdCompact(snap.allowances.gcpSpentUusd)
                let text: String
                if let q = primaryAgyHeadlineQuota(snapshot: snap) {
                    let suffix = q.windowBadge.isEmpty ? "" : " \(q.windowBadge)"
                    text = "\(usdStr) · \(q.remainingPct)%\(suffix)"
                } else {
                    text = usdStr
                }
                return MenuBarPresentation(
                    text: text,
                    tone: dotTone,
                    outlinedDot: false,
                    layoutSignature: "idle-gcp|\(text)|\(dotTone.rawValue)"
                )
            }
        }

        // Fast zero-syscall status.shm cold-boot hydration while UDS Subscribe connects
        if let shm = shmFallback, shm.isLive(nowWallS: nowWallS) {
            if shm.colabSocketEvidence == .violation {
                return MenuBarPresentation(
                    text: "BLOCK",
                    tone: .critical,
                    outlinedDot: false,
                    layoutSignature: "shm-block"
                )
            }
            if shm.reconciliationPending {
                return MenuBarPresentation(
                    text: "RECON",
                    tone: .warning,
                    outlinedDot: false,
                    layoutSignature: "shm-recon"
                )
            }
            // SHM has no account identity. Wait for the authenticated IPC snapshot.
            let text = CockpitFormatters.usdCompact(shm.gcpSpentUusd)
            return MenuBarPresentation(
                text: text,
                tone: .neutral,
                outlinedDot: false,
                layoutSignature: "shm-usd|\(text)"
            )
        }

        // State 5: Daemon offline
        return MenuBarPresentation(
            text: "ULTRA",
            tone: .muted,
            outlinedDot: true,
            layoutSignature: "offline"
        )
    }
}

private extension UInt64 {
    func saturatingAdd(_ rhs: UInt64) -> UInt64 {
        let (sum, overflow) = self.addingReportingOverflow(rhs)
        return overflow ? UInt64.max : sum
    }
}
