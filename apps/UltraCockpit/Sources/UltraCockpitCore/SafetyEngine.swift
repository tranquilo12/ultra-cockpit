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

    /// Applies transport and freshness guards to the daemon decision.
    public static func evaluateAdmission(
        snapshot: CockpitSnapshot?,
        daemonConnected: Bool,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> EffectiveAdmission {
        guard daemonConnected, let s = snapshot, s.daemonConnected else {
            return EffectiveAdmission(state: .blocked, reason: "Daemon offline. Reconnect or start daemon.",
                effectiveLedgerAgeS: snapshot.map { effectiveLedgerAgeS(snapshot: $0, nowWallS: nowWallS) } ?? 0,
                missingRelease: false, completeChecks: false)
        }
        let age = effectiveLedgerAgeS(snapshot: s, nowWallS: nowWallS)
        let state: AdmissionBannerState
        let reason: String
        if s.reconciliationPending {
            state = .blocked; reason = "Reconciliation pending."
        } else if !s.allowances.colabBalanceRecorded {
            state = .blocked; reason = "No Colab balance on record."
        } else if age > maxBalanceAgeS {
            state = .blocked; reason = "Refresh the stale balance."
        } else if s.admissionState == .allow && (remainingCooldownS(snapshot: s, nowWallS: nowWallS) ?? 0) > 0 {
            state = .hold; reason = "Settlement cooldown active."
        } else {
            state = s.admissionState; reason = s.admissionReason
        }
        return EffectiveAdmission(state: state, reason: reason, effectiveLedgerAgeS: age,
            missingRelease: false, completeChecks: true)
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
                laneMeta = "\(acct.profile.shortCode) · \(burning.count) \(unit) · \(CockpitFormatters.cuRateExact(acct.combinedRateMcuH))"
            }
        } else if enabledAccounts.count >= 2 && enabledAccounts.contains(where: { ($0.monitor ?? $0.colabApi?.monitor) != nil }) {
            let readings = enabledAccounts.compactMap { acct -> AccountReading? in
                guard acct.duplicateOfProfileId == nil else { return nil }
                return (acct.monitor ?? acct.colabApi?.monitor)?.current(at: nowWallS, connected: true)
            }
            let totalAssign = readings.reduce(UInt32(0)) { $0 + $1.activeAssignments }
            // With no current reading the count is unknown. It is not zero.
            let assignWord = readings.isEmpty
                ? "assignments unknown"
                : (totalAssign == 1 ? "1 assignment" : "\(totalAssign) assignments")
            laneMeta = "\(readings.count)/\(enabledAccounts.count) accts · \(assignWord)"
        } else if monitor != nil {
            laneMeta = current?.assignmentLabel ?? "Assignments unknown"
        } else if burning.isEmpty {
            laneMeta = "No Colab GPUs"
        } else {
            let unit = burning.count == 1 ? "lane" : "lanes"
            laneMeta = "\(burning.count) Colab \(unit) · \(CockpitFormatters.cuRateExact(snap.combinedRateMcuH))"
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
                subline: "\(rateBreach.profile.alias) rate \(CockpitFormatters.cuRateExact(rateBreach.combinedRateMcuH)) exceeds \(CockpitFormatters.cuRateExact(rateBreach.maxCombinedRateMcuH))",
                syncFreshnessLabel: freshness
            )
        }
        if snap.combinedRateMcuH > snap.maxCombinedRateMcuH {
            return HudHeaderStatus(
                badge: "BLOCKED",
                tone: .critical,
                outlinedDot: false,
                headlineMeta: laneMeta,
                subline: "Combined rate \(CockpitFormatters.cuRateExact(snap.combinedRateMcuH)) exceeds \(CockpitFormatters.cuRateExact(snap.maxCombinedRateMcuH))",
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
            let acctReady = acctCur != nil
                && admission.state == .allow
                && acct.g1Passed
                && acct.g11Passed
                && !acct.reconciliationPending
                && acct.duplicateOfProfileId == nil
            let badge: String
            let tone: SemanticTone
            if let cur = acctCur {
                badge = cur.rateMcuH > 0 ? "ACTIVE" : (acctReady ? "READY" : "MONITOR")
                tone = cur.rateMcuH > 0 ? .active : .neutral
            } else {
                badge = "MONITOR"
                tone = .warning
            }
            return HudHeaderStatus(
                badge: badge,
                tone: tone,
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
            let badge = !anyFresh ? "MONITOR" : (totalLiveRate > 0 ? "ACTIVE" : (admission.state == .allow ? "READY" : "MONITOR"))
            return HudHeaderStatus(
                badge: badge,
                tone: headerTone,
                outlinedDot: !anyFresh,
                headlineMeta: laneMeta,
                subline: admission.reason,
                syncFreshnessLabel: freshness
            )
        }

        if let monitor {
            let badge = current == nil ? "MONITOR" : (current!.rateMcuH > 0 ? "ACTIVE" : (admission.state == .allow ? "READY" : "MONITOR"))
            let tone: SemanticTone = current == nil ? .warning : (current!.rateMcuH > 0 ? .active : .neutral)
            return HudHeaderStatus(
                badge: badge,
                tone: tone,
                outlinedDot: current == nil,
                headlineMeta: laneMeta,
                subline: admission.reason,
                syncFreshnessLabel: monitor.history.isEmpty ? "" : CockpitFormatters.ageShort(admission.effectiveLedgerAgeS)
            )
        }

        // Tier 3: Active Burn -> Cobalt ACTIVE
        if !burning.isEmpty {
            let subline: String
            if burning.count == 1, let only = burning.first {
                subline = "\(only.accelerator.shortName) · \(only.ownerId) / \(only.jobLabel)"
            } else {
                subline = "Combined \(CockpitFormatters.cuRateExact(snap.combinedRateMcuH)) / \(CockpitFormatters.cuRateExact(snap.maxCombinedRateMcuH))"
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
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970),
        showsCountdown: Bool = true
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
                // With no visible surface no timer runs, so seconds would stay frozen.
                let text = showsCountdown ? "SET \(CockpitFormatters.mmss(rem))" : "SET"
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

// MARK: - Release 2.0 runtime control

/// One condition about a stop that the operator must see until it ends or they dismiss it.
public struct StopAlertItem: Equatable, Identifiable, Sendable {
    public let id: String
    public let message: String

    public init(id: String, message: String) {
        self.id = id
        self.message = message
    }
}

/// The persistent stop alert. Only a resolved condition or the operator removes a message.
/// A timer never removes one.
public struct StopAlertState: Equatable, Sendable {
    private struct FailedStop: Equatable, Sendable {
        let id: String
        let leaseIds: [String]
        let stopsAll: Bool
        let message: String
    }

    private var failures: [FailedStop] = []
    private var conditions: [StopAlertItem] = []
    private var dismissed: Set<String> = []

    public init() {}

    public var items: [StopAlertItem] {
        let failed = failures.map { StopAlertItem(id: $0.id, message: $0.message) }
        return failed + conditions.filter { !dismissed.contains($0.id) }
    }

    public var message: String? {
        items.isEmpty ? nil : items.map(\.message).joined(separator: "\n")
    }

    /// A stop request was refused, or its result is unknown.
    public mutating func recordFailure(leaseIds: [String], stopsAll: Bool = false, message: String) {
        let ids = leaseIds.sorted()
        let id = (stopsAll ? "failed-all:" : "failed:") + ids.joined(separator: ",")
        failures.removeAll { $0.id == id }
        failures.append(FailedStop(id: id, leaseIds: ids, stopsAll: stopsAll, message: message))
    }

    /// The daemon recorded a stop for these leases. An accepted Stop All covers each open lease,
    /// but a stop of selected leases never ends a failed Stop All.
    public mutating func recordAccepted(leaseIds: [String], stopsAll: Bool = false) {
        if stopsAll {
            failures = []
            return
        }
        let accepted = Set(leaseIds)
        failures.removeAll { !$0.stopsAll && $0.leaseIds.allSatisfy(accepted.contains) }
    }

    /// Take the conditions of a current snapshot. A failed stop ends when each of its leases is
    /// gone or has a recorded stop. A failed Stop All ends only when that holds for every Colab
    /// and GCE lease (and stays alive while `gceLeases` is unavailable / `nil`).
    public mutating func ingest(
        _ snapshot: CockpitSnapshot,
        gceLeases: [GceLeaseView]? = nil
    ) {
        conditions = SafetyEngine.stopAlertConditions(snapshot)
        func coveredColab(_ lease: RuntimeLeaseV4View) -> Bool {
            lease.state.isTerminal || lease.stop_requested_wall_s != nil
                || lease.release_confirmed_wall_s != nil
        }
        func coveredGce(_ lease: GceLeaseView) -> Bool {
            lease.state.isTerminal || lease.stop_requested_wall_s != nil
                || lease.release_confirmed_wall_s != nil
        }
        failures.removeAll { failed in
            if failed.stopsAll {
                guard let gceLeases else { return false }
                return snapshot.runtimeLeases.allSatisfy(coveredColab)
                    && gceLeases.allSatisfy(coveredGce)
            }
            return failed.leaseIds.allSatisfy { id in
                if id.hasPrefix("gce-") {
                    guard let gceLeases else { return false }
                    return gceLeases.first { $0.lease_id == id }.map(coveredGce) ?? true
                }
                return snapshot.runtimeLeases.first { $0.lease_id == id }.map(coveredColab) ?? true
            }
        }
        // A condition that ends and then returns must show again.
        dismissed.formIntersection(conditions.map(\.id))
    }

    /// The operator read the alert and closed it.
    public mutating func dismiss() {
        failures = []
        dismissed.formUnion(conditions.map(\.id))
    }
}

/// The lease set of one Stop All confirmation. The request sends exactly this set.
public struct FrozenStopAll: Equatable, Identifiable, Sendable {
    /// The identity of this confirmation.
    public let id: String
    public let leaseIds: [String]
    public let lines: [String]
}

/// How the open leases changed after a confirmation froze them.
public struct LeaseSetDrift: Equatable, Sendable {
    public let added: [String]
    public let removed: [String]
    public var isEmpty: Bool { added.isEmpty && removed.isEmpty }
}

/// Idempotency keys of requests whose result is unknown.
public struct RetryKeys: Sendable {
    private var keys: [String: String] = [:]

    public init() {}

    /// The kept key of this exact request, else a new one.
    public mutating func key(for request: PublicIpcRequest) -> String {
        let hash = (try? request.canonicalRequestHash()) ?? UUID().uuidString
        if let key = keys[hash] { return key }
        let key = UUID().uuidString.lowercased()
        keys[hash] = key
        return key
    }

    /// The daemon answered, so the next try is a new command.
    public mutating func settle(_ request: PublicIpcRequest) {
        guard let hash = try? request.canonicalRequestHash() else { return }
        keys[hash] = nil
    }
}

/// A local forecast of one launch. The daemon decides admission; this only helps the operator.
public struct RuntimeLaunchEstimate: Equatable, Sendable {
    public let rateMcuH: Int64
    public let tailS: UInt64
    /// The reservation that this Mac expects.
    public let reservedMcu: Int64
    /// The most that an approval covers: the reservation with the long tail.
    public let ceilingMcu: Int64
    public let combinedRateMcuH: Int64
    public let maxCombinedRateMcuH: Int64
    public let balanceMcu: Int64?
    public let openReservedMcu: Int64
    public let postAdmissionMcu: Int64?
    public let floorMcu: Int64
    public let ownerRemainingAfterMcu: Int64?

    public var warnings: [String] {
        var found: [String] = []
        if combinedRateMcuH > maxCombinedRateMcuH {
            found.append("The combined rate is above the cap.")
        }
        if let post = postAdmissionMcu {
            if post < floorMcu { found.append("The balance goes below the reserve floor.") }
        } else {
            found.append("No current balance for this account.")
        }
        if let owner = ownerRemainingAfterMcu, owner < 0 {
            found.append("The reservation is above the remaining budget of this owner.")
        }
        return found
    }
}

public extension SafetyEngine {
    /// Tail that the daemon adds to a reservation before and after gates G1 to G3 pass.
    static let preGateTailS: UInt64 = 5_400
    static let postGateTailS: UInt64 = 960

    // MARK: Ledger age

    /// Age of the newest balance reading, or `nil` if no reading supports an age.
    ///
    /// `ledger_age_s` is 0 without a history, which does not mean "fresh". IPC v4 also does not
    /// advance it on a read, so the age comes from the reading time.
    static func knownLedgerAgeS(
        snapshot: CockpitSnapshot,
        accountId: String? = nil,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> UInt64? {
        let primary = snapshot.accounts.first { $0.profile.profileId == "per" }
            ?? snapshot.accounts.first
        let account = accountId.flatMap { id in
            snapshot.accounts.first { $0.profile.profileId == id }
        } ?? primary
        guard let account, let monitor = account.monitor ?? account.colabApi?.monitor,
              let observed = monitor.history.first?.observedWallS
        else { return nil }
        let fromReading = nowWallS > observed ? UInt64(nowWallS - observed) : 0
        guard account.profile.profileId == primary?.profile.profileId else { return fromReading }
        return max(fromReading, effectiveLedgerAgeS(snapshot: snapshot, nowWallS: nowWallS))
    }

    // MARK: Stop alerts and frozen targets

    static func stopAlertConditions(_ snapshot: CockpitSnapshot) -> [StopAlertItem] {
        var items: [StopAlertItem] = []
        if let alert = snapshot.stopWorkerAlert, !alert.isEmpty {
            // The elapsed time and the attempt count change in each snapshot. They must not
            // make a dismissed alert new.
            let identity = alert.replacingOccurrences(
                of: #"\b\d+ (s|attempts)\b"#, with: "# $1", options: .regularExpression)
            items.append(StopAlertItem(id: "worker:" + identity, message: alert))
        }
        for timeline in snapshot.stopTimelines where timeline.manual_action_required {
            // The worker alert already names this lease and tells the operator to check it.
            if snapshot.stopWorkerAlert?.contains(timeline.lease_id) == true { continue }
            items.append(StopAlertItem(
                id: "manual:" + timeline.lease_id,
                message: "Manual action is necessary for \(timeline.lease_id). "
                    + "The daemon cannot confirm its state. Check it in Google Colab."))
        }
        return items
    }

    /// Each lease that is not terminal (Colab + GCE). `StopAllConfirmed` must name exactly this
    /// set, including leases waiting for settlement.
    static func openLeaseIds(
        _ snapshot: CockpitSnapshot,
        gceLeases: [GceLeaseView] = []
    ) -> [String] {
        let colab = snapshot.runtimeLeases.filter { !$0.state.isTerminal }.map(\.lease_id)
        let gce = gceLeases.filter { !$0.state.isTerminal }.map(\.lease_id)
        return (colab + gce).sorted()
    }

    static func freezeStopAll(
        _ snapshot: CockpitSnapshot,
        gceLeases: [GceLeaseView] = [],
        id: String = UUID().uuidString.lowercased()
    ) -> FrozenStopAll? {
        let openColab = snapshot.runtimeLeases
            .filter { !$0.state.isTerminal }
            .map { lease in
                (
                    id: lease.lease_id,
                    line: "\(lease.lease_id) · \(lease.profile_id) · \(lease.owner_id) · "
                        + "\(hardwareLabel(lease.hardware_key)) · \(lease.state.shortLabel)"
                )
            }
        let openGce = gceLeases
            .filter { !$0.state.isTerminal }
            .map { lease in
                (
                    id: lease.lease_id,
                    line: "\(lease.lease_id) · GCE · \(lease.owner_id) · "
                        + "\(lease.machine_type) · \(lease.state.shortLabel)"
                )
            }
        let combined = (openColab + openGce).sorted { $0.id < $1.id }
        guard !combined.isEmpty else { return nil }
        return FrozenStopAll(
            id: id,
            leaseIds: combined.map(\.id),
            lines: combined.map(\.line)
        )
    }

    /// True if a create of this lease can still be unclear, or if an upgraded quarantined lease is
    /// still open. The daemon checks the rest of the conditions itself.
    static func mayConfirmAbsent(_ lease: RuntimeLeaseV4View) -> Bool {
        if lease.quarantined && !lease.state.isTerminal {
            return true
        }
        return lease.runtime_id == nil
            && (lease.state == .starting || lease.state == .unknown || lease.state == .stopRequested)
    }

    /// A typed time limit in whole minutes, from 1 minute to 1 day.
    static func boundedTtlMinutes(_ minutes: Double) -> UInt64 {
        guard minutes.isFinite else { return 1 }
        return UInt64(min(max(minutes.rounded(), 1), 1_440))
    }

    static func stopAllDrift(
        _ frozen: FrozenStopAll,
        _ snapshot: CockpitSnapshot,
        gceLeases: [GceLeaseView] = []
    ) -> LeaseSetDrift {
        let open = Set(openLeaseIds(snapshot, gceLeases: gceLeases))
        let seen = Set(frozen.leaseIds)
        return LeaseSetDrift(added: open.subtracting(seen).sorted(), removed: seen.subtracting(open).sorted())
    }

    /// A loopback proxy lives only while its lease is active and has no stop.
    static func liveConnections(
        _ connections: [String: RuntimeConnectionView],
        snapshot: CockpitSnapshot
    ) -> [String: RuntimeConnectionView] {
        connections.filter { entry in
            snapshot.runtimeLeases.contains {
                $0.lease_id == entry.key && $0.state == .active && $0.stop_requested_wall_s == nil
            }
        }
    }

    // MARK: Hardware and launch forecast

    /// `VARIANT_GPU/L4/SHAPE_STANDARD` becomes `L4`. An unknown text stays whole.
    static func hardwareLabel(_ key: String) -> String {
        let parts = key.split(separator: "/").map(String.init)
        guard parts.count == 3 else { return key }
        let lane = parts[0] == "VARIANT_TPU" ? "TPU " : ""
        let shape = parts[2] == "SHAPE_STANDARD"
            ? ""
            : " " + parts[2].replacingOccurrences(of: "SHAPE_", with: "")
        return lane + parts[1] + shape
    }

    /// Planning rate of the Rust `Accelerator` table, for reference only. Admission uses only a
    /// measured rate from the hardware catalogue.
    static func planningRateMcuH(_ key: String) -> Int64? {
        switch key {
        case "VARIANT_GPU/G4/SHAPE_STANDARD": return 12_880
        case "VARIANT_GPU/A100/SHAPE_STANDARD": return 15_157
        case "VARIANT_GPU/L4/SHAPE_STANDARD": return 2_588
        case "VARIANT_TPU/V6E1/SHAPE_STANDARD": return 7_004
        case "VARIANT_TPU/V5E1/SHAPE_STANDARD": return 3_554
        default: return nil
        }
    }

    static func gatePassed(_ gateId: String, in snapshot: CockpitSnapshot) -> Bool {
        snapshot.gates.contains { $0.gateId == gateId && $0.status == .pass }
    }

    static func expectedTailS(_ snapshot: CockpitSnapshot, profileId: String) -> UInt64 {
        let account = snapshot.accounts.first { $0.profile.profileId == profileId }
        let passed = account?.g1Passed == true
            && ["G1", "G2", "G3"].allSatisfy { gatePassed($0, in: snapshot) }
        return passed ? postGateTailS : preGateTailS
    }

    /// `ceil(rate * (ttl + tail) / 3600)`, the reservation formula of the daemon.
    static func reservationMcu(rateMcuH: Int64, ttlS: UInt64, tailS: UInt64) -> Int64 {
        let (total, sumOverflow) = ttlS.addingReportingOverflow(tailS)
        let (product, overflow) = UInt64(max(0, rateMcuH)).multipliedReportingOverflow(by: total)
        guard !sumOverflow, !overflow else { return Int64.max }
        return Int64(clamping: product / 3_600 + (product % 3_600 == 0 ? 0 : 1))
    }

    static func estimateLaunch(
        snapshot: CockpitSnapshot,
        profileId: String,
        ownerId: String,
        rateMcuH: Int64,
        ttlS: UInt64,
        nowWallS: Int64 = Int64(Date().timeIntervalSince1970)
    ) -> RuntimeLaunchEstimate {
        let account = snapshot.accounts.first { $0.profile.profileId == profileId }
        let open = snapshot.runtimeLeases.filter { !$0.state.isTerminal }
        let tail = expectedTailS(snapshot, profileId: profileId)
        let reserved = reservationMcu(rateMcuH: rateMcuH, ttlS: ttlS, tailS: tail)
        // The snapshot cannot show which tail admission will use: it checks G1 to G3 for the
        // account and the hardware. A lower ceiling would refuse the launch after Touch ID.
        let ceiling = reservationMcu(rateMcuH: rateMcuH, ttlS: ttlS, tailS: preGateTailS)
        let openReserved = open.filter { $0.profile_id == profileId }
            .reduce(Int64(0)) { $0 + $1.reserved_mcu }
        let monitor = account.flatMap { $0.monitor ?? $0.colabApi?.monitor }
        let balance = monitor?.current(at: nowWallS, connected: snapshot.daemonConnected)?.balanceMcu
        let ownerRemaining = snapshot.ownerMonthlyUsage.first { $0.owner_id == ownerId }?.colab_remaining_mcu
            ?? snapshot.owners.first { $0.ownerId == ownerId }?.colabRemainingMcu
        return RuntimeLaunchEstimate(
            rateMcuH: rateMcuH,
            tailS: tail,
            reservedMcu: reserved,
            ceilingMcu: ceiling,
            combinedRateMcuH: open.reduce(rateMcuH) { $0 + $1.rate_max_mcu_h },
            maxCombinedRateMcuH: snapshot.maxCombinedRateMcuH,
            balanceMcu: balance,
            openReservedMcu: openReserved,
            postAdmissionMcu: balance.map { $0 - openReserved - ceiling },
            floorMcu: account?.colabFloorMcu ?? snapshot.allowances.colabFloorMcu,
            ownerRemainingAfterMcu: ownerRemaining.map { $0 - ceiling }
        )
    }

    // MARK: Operator input

    /// Each refusal reason with the daemon's own names and values.
    static func refusalLines(_ decision: RuntimeAdmissionDecision) -> [String] {
        decision.reasons.map { reason in
            let values = reason.details.sorted { $0.key < $1.key }
                .map { "\($0.key)=\($0.value)" }
                .joined(separator: ", ")
            return values.isEmpty ? reason.code : "\(reason.code) · \(values)"
        }
    }

    /// The same limits as the ledger, so that a wrong value stops before the Touch ID prompt.
    static func accountFormProblems(_ request: AccountUpsertRequest) -> [String] {
        func asciiAlnum(_ c: Character) -> Bool { c.isASCII && (c.isLetter || c.isNumber) }
        var problems: [String] = []
        let id = request.profile_id
        if id.isEmpty || id.count > 32
            || !id.allSatisfy({ (asciiAlnum($0) && !$0.isUppercase) || $0 == "-" || $0 == "_" }) {
            problems.append("Profile ID: 1 to 32 lowercase letters, digits, '-' or '_'.")
        }
        if request.alias.trimmingCharacters(in: .whitespaces).isEmpty || request.alias.utf8.count > 32 {
            problems.append("Alias: 1 to 32 characters.")
        }
        if request.short_code.isEmpty || request.short_code.count > 6
            || !request.short_code.allSatisfy(asciiAlnum) {
            problems.append("Short code: 1 to 6 letters or digits.")
        }
        if request.keychain_service.trimmingCharacters(in: .whitespaces).isEmpty
            || request.keychain_account.trimmingCharacters(in: .whitespaces).isEmpty {
            problems.append("Keychain service and account are necessary.")
        }
        if request.colab_auth != "oauth" && request.colab_auth != "adc" {
            problems.append("Colab sign-in must be oauth or adc.")
        }
        return problems
    }
}

private extension UInt64 {
    func saturatingAdd(_ rhs: UInt64) -> UInt64 {
        let (sum, overflow) = self.addingReportingOverflow(rhs)
        return overflow ? UInt64.max : sum
    }
}
