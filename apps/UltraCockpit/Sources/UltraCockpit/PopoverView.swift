import AppKit
import SwiftUI
import UltraCockpitCore

/// Two-Tile High-Contrast Frosted HUD (`376 pt` content width + `16 pt` outer gutter).
/// Zero scrollbars, 3-size typographic hierarchy (`13 / 12 / 11 pt`), tabular numbers.
struct PopoverView: View {
    @Bindable var store: CockpitStore
    var onOpenControlCentre: (() -> Void)? = nil
    var onContentSizeChange: ((CGSize) -> Void)? = nil

    @State private var showBalanceEditor: Bool = false
    @State private var balanceCuInput: String = ""
    @State private var selectedCheckId: String? = nil
    @State private var showColabDrills: Bool = false
    @State private var hoveredAccountId: String? = nil
    @State private var hoveredCheckId: String? = nil
    /// The lease set of an open Stop All confirmation.
    @State private var frozenStopAll: FrozenStopAll? = nil
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        VStack(spacing: 8) {
            if let alert = store.persistentStopAlert {
                stopAlertTile(alert)
            }
            if let risk = riskMessage {
                statusBannerPill(risk)
                    .accessibilityLabel("Risk alert")
                    .accessibilityValue(risk)
            }
            if let banner = store.statusBanner {
                statusBannerPill(banner)
                    .transition(.opacity.combined(with: .move(edge: .top)))
            }

            operationsTile
            telemetryTile
        }
        .animation(HudMotion.tabSwitch, value: store.statusBanner != nil)
        .frame(width: 376)
        // Clear outer gutter so tile shadows and crisp rims never clip
        .padding(16)
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGSize.self) { proxy in
            proxy.size
        } action: { newSize in
            onContentSizeChange?(newSize)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(Color.clear)
        .onChange(of: store.isPopoverOpen) { _, open in
            if !open {
                showBalanceEditor = false
                selectedCheckId = nil
                showColabDrills = false
                frozenStopAll = nil
            }
        }
        .onChange(of: store.selectedAccountId) { _, _ in
            if showBalanceEditor {
                withAnimation(HudMotion.expand) {
                    showBalanceEditor = false
                }
            }
            balanceCuInput = ""
        }
    }

    private var riskMessage: String? {
        guard store.daemonConnected else { return "Daemon disconnected. Runtime status is unknown." }
        guard let snapshot = store.snapshot else { return "Runtime status is unknown." }
        if snapshot.reconciliationPending { return "Reconciliation is pending." }
        let atRisk = snapshot.activeLeases.contains { lease in
            guard lease.state == .active || lease.state == .stopRequested || lease.state == .unknown else { return false }
            let account = snapshot.accounts.first { $0.profile.profileId == lease.accountId }
            let monitor: ColabMonitor?
            if let account {
                monitor = account.monitor ?? account.colabApi?.monitor
            } else {
                monitor = snapshot.accounts.isEmpty ? snapshot.colabApi?.monitor : nil
            }
            return monitor?.current(at: store.liveWallS, connected: store.daemonConnected) == nil
        }
        return atRisk ? "A running or stopping lease has no current Colab observation." : nil
    }

    // MARK: - Transient Banner

    private func statusBannerPill(_ text: String) -> some View {
        HStack(spacing: 6) {
            Text(text)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(HudInk.primary(colorScheme))
                .lineLimit(4)
                .fixedSize(horizontal: false, vertical: true)
                .help(text)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .hudTileSurface(in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    // MARK: - Persistent Stop Alert & Emergency Stop

    /// No timer removes this. Only a resolved condition or Dismiss does.
    private func stopAlertTile(_ message: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text("Stop alert")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(HudInk.critical(colorScheme))
                    .accessibilityAddTraits(.isHeader)
                Spacer()
                QuietCapsuleButton(title: "Dismiss", help: "Close this alert. It returns if the condition changes.") {
                    store.dismissStopAlert()
                }
                .accessibilityLabel("Dismiss stop alert")
            }
            Text(message)
                .font(.system(size: 11))
                .foregroundStyle(HudInk.primary(colorScheme))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityLabel("Stop alert")
                .accessibilityValue(message)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .hudTileSurface(in: RoundedRectangle(cornerRadius: 16, style: .continuous))
    }

    private func runtimeRow(_ lease: RuntimeLeaseV4View) -> some View {
        let code = store.enabledAccounts.first { $0.profile.profileId == lease.profile_id }?.profile.shortCode
        let prefix = (store.enabledAccounts.count > 1 && code != nil) ? "[\(code!)] " : ""
        let stopping = store.stoppingLeaseIds.contains(lease.lease_id)
        let hardware = SafetyEngine.hardwareLabel(lease.hardware_key)
        return VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                QuietStatusDot(
                    color: leaseDotColor(lease.state),
                    size: 6.5,
                    outlined: !lease.state.potentiallyBurning
                )
                Text(prefix + hardware)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                Text("\(lease.owner_id) · \(lease.state.shortLabel)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(HudInk.secondary(colorScheme))
                    .lineLimit(1)
                Spacer(minLength: 4)
                Text(CockpitFormatters.cuRate(lease.rate_max_mcu_h))
                    .font(.system(size: 12, weight: .medium, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.primary(colorScheme))
            }
            .accessibilityElement(children: .combine)
            HStack(spacing: 6) {
                Text("\(lease.job_label) · Reserved \(CockpitFormatters.cuShort(lease.reserved_mcu)) CU")
                    .font(.system(size: 11, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .lineLimit(1)
                Spacer(minLength: 4)
                QuietCapsuleButton(
                    title: stopping ? "Stopping…" : "Stop",
                    tint: HudInk.critical(colorScheme),
                    isDisabled: stopping || lease.release_confirmed_wall_s != nil,
                    help: "Stop this runtime now. No Touch ID."
                ) {
                    store.stopSelected(leaseIds: [lease.lease_id], reason: "Operator stop from the menu bar")
                }
                .accessibilityLabel("Stop \(hardware) runtime of \(lease.owner_id)")
            }
        }
    }

    @ViewBuilder
    private func stopAllBlock(_ snap: CockpitSnapshot) -> some View {
        if let frozen = frozenStopAll {
            let drift = SafetyEngine.stopAllDrift(frozen, snap)
            VStack(alignment: .leading, spacing: 4) {
                Text("Stop these \(frozen.leaseIds.count) runtime(s) in all accounts?")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                    .accessibilityAddTraits(.isHeader)
                ForEach(frozen.lines, id: \.self) { line in
                    Text(line)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(HudInk.secondary(colorScheme))
                        .fixedSize(horizontal: false, vertical: true)
                }
                if !drift.isEmpty {
                    Text("The open runtimes changed. Review them again.")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(HudInk.warning(colorScheme))
                }
                HStack(spacing: 6) {
                    Spacer()
                    QuietCapsuleButton(title: "Cancel", help: "Send no stop") {
                        frozenStopAll = nil
                    }
                    if drift.isEmpty {
                        QuietCapsuleButton(
                            title: "Stop \(frozen.leaseIds.count)",
                            tint: HudInk.critical(colorScheme),
                            help: "Stop exactly the runtimes in this list"
                        ) {
                            store.stopAllConfirmed(
                                expectedLeaseIds: frozen.leaseIds,
                                reason: "Operator stop all from the menu bar")
                            frozenStopAll = nil
                        }
                    } else {
                        QuietCapsuleButton(title: "Review again", help: "Freeze the current list") {
                            frozenStopAll = SafetyEngine.freezeStopAll(snap)
                        }
                    }
                }
            }
        } else {
            HStack {
                Spacer()
                QuietCapsuleButton(
                    title: "Stop All…",
                    tint: HudInk.critical(colorScheme),
                    help: "Show each open runtime, then stop them"
                ) {
                    frozenStopAll = SafetyEngine.freezeStopAll(snap)
                }
            }
        }
    }

    // MARK: - Tile 1: Two-Tier Status & Active Compute Lanes

    private var operationsTile: some View {
        let header = store.hudHeader
        let snap = store.snapshot
        let connected = store.daemonConnected && (snap?.daemonConnected ?? false)
        let sublineText = connected ? header.subline : (store.lastDisconnectReason ?? header.subline)
        let sublineColor: Color
        switch header.tone {
        case .critical:
            sublineColor = HudInk.critical(colorScheme)
        case .warning:
            sublineColor = HudInk.warning(colorScheme)
        case .neutral, .muted, .active:
            sublineColor = HudInk.secondary(colorScheme)
        }

        return VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 6) {
                // Header Row: Dot + Badge + Headline Meta + Sync Freshness + Sync Icon
                HStack(spacing: 6) {
                    QuietStatusDot(
                        color: toneColor(header.tone),
                        size: 7,
                        outlined: header.outlinedDot
                    )

                    Text(header.badge)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(HudInk.primary(colorScheme))

                    if !header.headlineMeta.isEmpty {
                        Text(header.headlineMeta)
                            .font(.system(size: 12))
                            .foregroundStyle(HudInk.secondary(colorScheme))
                            .lineLimit(1)
                    }

                    Spacer(minLength: 4)

                    if !header.syncFreshnessLabel.isEmpty {
                        Text(header.syncFreshnessLabel)
                            .font(.system(size: 11, design: .monospaced).monospacedDigit())
                            .foregroundStyle(HudInk.muted(colorScheme))
                    }

                    BorderlessIconButton(
                        systemName: "arrow.clockwise",
                        isDisabled: !connected || store.isBusyAction,
                        help: "Sync live GCP, Agy, Colab & local probes"
                    ) {
                        store.syncTelemetry()
                    }
                }

                .accessibilityElement(children: .combine)
                .accessibilityLabel("Daemon status")
                .accessibilityValue("\(header.badge). \(header.headlineMeta). \(header.syncFreshnessLabel)")

                // Plain-English infrastructure summary when idle; concrete fault/hold cause when alerting
                Text(sublineText)
                    .font(.system(size: 11))
                    .foregroundStyle(sublineColor)
                    .lineLimit((header.tone == .critical || header.tone == .warning || !connected) ? 2 : 1)

                if !connected {
                    HStack {
                        if !store.lastShmAgeLabel.isEmpty {
                            Text(store.lastShmAgeLabel)
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(HudInk.muted(colorScheme))
                        }
                        Spacer()
                        QuietCapsuleButton(
                            title: "Start Daemon",
                            systemName: "play.fill",
                            help: "Bootstrap & start local.ultra-cockpit.daemon"
                        ) {
                            store.startDaemon()
                        }
                    }
                    .padding(.top, 2)
                }

                // Combined rate bar when any lease is active
                let scopedLeases: [LeaseView] = {
                    guard let snap else { return [] }
                    if let sel = store.selectedAccount {
                        return snap.activeLeases.filter { $0.accountId == sel.profile.profileId }
                    }
                    return snap.activeLeases
                }()
                let scopedRate = store.selectedAccount?.combinedRateMcuH ?? snap?.combinedRateMcuH ?? 0
                let scopedMaxRate = store.selectedAccount?.maxCombinedRateMcuH ?? snap?.maxCombinedRateMcuH ?? 18_000

                if snap != nil, connected, !scopedLeases.isEmpty || scopedRate > 0 {
                    let frac = scopedMaxRate > 0
                        ? Double(scopedRate) / Double(scopedMaxRate)
                        : 0
                    let overLimit = scopedRate > scopedMaxRate
                    VStack(spacing: 4) {
                        HStack {
                            Text("Local plan · Rate limit")
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(HudInk.muted(colorScheme))
                            Spacer()
                            Text("\(CockpitFormatters.cuRate(scopedRate)) / \(CockpitFormatters.cuRate(scopedMaxRate))")
                                .font(.system(size: 11, design: .monospaced).monospacedDigit())
                                .foregroundStyle(overLimit ? HudInk.critical(colorScheme) : HudInk.secondary(colorScheme))
                        }
                        QuietProgressBar(
                            fraction: frac,
                            tint: overLimit ? HudInk.critical(colorScheme) : HudInk.accent(colorScheme),
                            height: 5.5
                        )
                    }
                    .padding(.top, 2)
                }

                // Active / Non-Released Leases. Stop stays available with the last known list:
                // a lost subscription does not mean that the daemon cannot take a stop.
                if let snap, !SafetyEngine.openLeaseIds(snap).isEmpty {
                    let runtimes = snap.runtimeLeases.filter { !$0.state.isTerminal }
                    let scoped = runtimes.filter {
                        store.selectedAccount == nil
                            || $0.profile_id == store.selectedAccount?.profile.profileId
                    }
                    if !connected {
                        Text("Last known runtimes")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(HudInk.warning(colorScheme))
                    }
                    ForEach(scoped, id: \.lease_id) { lease in
                        HairlineDivider().padding(.vertical, 2)
                        runtimeRow(lease)
                    }
                    if scoped.count < runtimes.count {
                        Text("\(runtimes.count - scoped.count) more in other accounts")
                            .font(.system(size: 11))
                            .foregroundStyle(HudInk.muted(colorScheme))
                    }
                    stopAllBlock(snap)
                } else if snap != nil, connected, !scopedLeases.isEmpty {
                    ForEach(scopedLeases) { lease in
                        HairlineDivider().padding(.vertical, 2)
                        leaseRow(lease)
                    }
                }
                if let snap, connected, snap.settlement.awaitingBalanceRefresh || snap.reconciliationPending {
                    Text(snap.settlement.label)
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.warning(colorScheme))
                }

                HStack {
                    Spacer()
                    QuietCapsuleButton(
                        title: "Control Centre",
                        systemName: "macwindow",
                        help: "Open the Control Centre (⌘O)"
                    ) {
                        onOpenControlCentre?()
                    }
                    .keyboardShortcut("o", modifiers: .command)
                    .accessibilityHint("Runtimes, launch, budgets and accounts.")
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 11)

            if store.accountScopeOptions.count > 1 {
                HairlineDivider()
                AccountScopeSwitch(
                    options: store.accountScopeOptions,
                    selection: $store.selectedAccountId
                )
                .padding(.horizontal, 12)
                .padding(.vertical, 7)
            }
        }
        .hudTileSurface(in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .animation(HudMotion.tabSwitch, value: store.selectedAccountId)
    }

    private func leaseRow(_ lease: LeaseView) -> some View {
        let acctCode = store.enabledAccounts.first(where: { $0.profile.profileId == lease.accountId })?.profile.shortCode
        let acctPrefix = (store.enabledAccounts.count > 1 && acctCode != nil) ? "[\(acctCode!)] " : ""
        return VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                QuietStatusDot(
                    color: leaseDotColor(lease.state),
                    size: 6.5,
                    outlined: !lease.state.potentiallyBurning
                )

                Text(acctPrefix + "Local · " + lease.accelerator.shortName)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))

                Text("\(lease.ownerId) · \(lease.state.shortLabel)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(HudInk.secondary(colorScheme))
                    .lineLimit(1)

                Spacer(minLength: 4)

                Text(CockpitFormatters.cuRate(lease.rateMaxMcuH))
                    .font(.system(size: 12, weight: .medium, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.primary(colorScheme))
            }

            HStack(spacing: 6) {
                Text("\(lease.jobLabel) · Reserved \(CockpitFormatters.cuShort(lease.reservedMcu)) CU")
                    .font(.system(size: 11, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .lineLimit(1)

                Spacer(minLength: 4)

            }
        }
    }

    // MARK: - Tile 2: Zero-Scrollbar Tabbed Body (Usage | Services | Checks)

    private var telemetryTile: some View {
        let snap = store.snapshot

        return VStack(spacing: 0) {
            SmoothMorphLayout(activeTag: store.activeTab.rawValue) {
                switch store.activeTab {
                case .overview:
                    usageTab(snap)
                        .morphBranchTag(HudTab.overview.rawValue)
                        .transition(.opacity)
                case .services:
                    servicesTab(snap)
                        .morphBranchTag(HudTab.services.rawValue)
                        .transition(.opacity)
                case .gates:
                    checksTab(snap)
                        .morphBranchTag(HudTab.gates.rawValue)
                        .transition(.opacity)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .clipped()

            HairlineDivider()
            footerBar
        }
        .hudTileSurface(in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .animation(HudMotion.tabSwitch, value: store.activeTab)
        .animation(HudMotion.tabSwitch, value: store.selectedAccountId)
    }

    // MARK: - Tab 1: Usage (Overall Weekly First + Reset Countdowns + GCP + Colab)

    private func usageTab(_ snap: CockpitSnapshot?) -> some View {
        VStack(alignment: .leading, spacing: 11) {
            agyUsageSection(snap)
            HairlineDivider()
            gcpUsageSection(snap)
            HairlineDivider()
            colabUsageSection(snap)
        }
    }

    @ViewBuilder
    private func agyUsageSection(_ snap: CockpitSnapshot?) -> some View {
        let q = store.scopedAgyQuota
        let selectedAcct = store.selectedAccount
        let isInactiveSingle = (selectedAcct != nil && !store.agyIsLiveForScope)

        VStack(alignment: .leading, spacing: 6.5) {
            HStack(spacing: 6) {
                Text("Google AI Ultra Quota")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                Spacer(minLength: 4)
                if isInactiveSingle, let acct = selectedAcct {
                    Text(store.agyScopeTag)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                    if store.daemonConnected {
                        QuietCapsuleButton(
                            title: "Set active",
                            isDisabled: store.isBusyAction,
                            help: "Tag \(acct.profile.alias) as the active signed-in agy CLI account"
                        ) {
                            store.setActiveAgyAccount(profileId: acct.profile.profileId)
                        }
                    }
                } else if let q {
                    if q.ok {
                        Text(store.agyScopeTag.isEmpty ? "agy \(q.cliVersion)" : store.agyScopeTag)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(HudInk.muted(colorScheme))
                    } else {
                        Text(q.error ?? "Unavailable")
                            .font(.system(size: 11))
                            .foregroundStyle(HudInk.warning(colorScheme))
                            .lineLimit(1)
                    }
                } else {
                    Text("Unavailable")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                }
            }
            .help("Weekly is your Google AI Ultra tier allowance; 5h burst smooths short-term demand.")

            if let q, q.ok, !store.agyQuotaRows.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(store.agyQuotaRows) { row in
                        let lowQuota = row.remainingPct <= 20
                        let activeTint: Color = lowQuota
                            ? HudInk.warning(colorScheme)
                            : (row.isFocal ? HudInk.accent(colorScheme) : HudInk.primary(colorScheme).opacity(0.82))
                        let barTint: Color = isInactiveSingle
                            ? HudInk.muted(colorScheme).opacity(0.75)
                            : activeTint
                        let isUntouched3P = !row.label.hasPrefix("Gemini") && row.remainingPct == 100
                        let rightText = row.resetCountdown.map { "\(row.remainingPct)% · \($0)" } ?? "\(row.remainingPct)%"

                        HStack(spacing: 8) {
                            Text(row.label)
                                .font(.system(size: 12, weight: row.isFocal && !isInactiveSingle ? .semibold : .regular))
                                .foregroundStyle(
                                    (isInactiveSingle || isUntouched3P)
                                        ? HudInk.secondary(colorScheme)
                                        : HudInk.primary(colorScheme)
                                )
                                .frame(width: 118, alignment: .leading)
                                .lineLimit(1)

                            QuietProgressBar(
                                fraction: Double(row.remainingPct) / 100.0,
                                tint: barTint,
                                height: 5.5
                            )

                            Text(rightText)
                                .font(.system(size: 11, weight: (row.isFocal || lowQuota) && !isInactiveSingle ? .semibold : .medium, design: .monospaced).monospacedDigit())
                                .foregroundStyle(
                                    isInactiveSingle
                                        ? HudInk.muted(colorScheme)
                                        : (lowQuota
                                            ? HudInk.warning(colorScheme)
                                            : ((row.isFocal || !isUntouched3P) ? HudInk.primary(colorScheme) : HudInk.secondary(colorScheme)))
                                )
                                .frame(width: 104, alignment: .trailing)
                                .lineLimit(1)
                        }
                    }
                }
            } else if isInactiveSingle {
                Text("No cached snapshot yet — sign into agy with this account, then select Set active.")
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .lineLimit(2)
            } else {
                Text(snap?.allowances.codingWindowLabel ?? "Waiting for quota sync")
                    .font(.system(size: 12, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.secondary(colorScheme))
                    .lineLimit(1)
            }

            if let inactiveLine = store.inactiveAgySummary {
                Text(inactiveLine)
                    .font(.system(size: 11, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .lineLimit(1)
            }
        }
    }

    @ViewBuilder
    private func gcpUsageSection(_ snap: CockpitSnapshot?) -> some View {
        let spent = store.scopedGcpSpentUusd
        let cap = store.scopedGcpCapUusd
        let hourly = store.scopedGcpHourlyUusd
        let bq = store.scopedGcpBilling
        let frac = cap > 0 ? Double(spent) / Double(cap) : 0

        VStack(alignment: .leading, spacing: 5.5) {
            HStack {
                Text(store.selectedAccount.map { "GCP Spend · \($0.profile.shortCode)" } ?? "GCP Monthly Spend")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                Spacer()
                Text("\(CockpitFormatters.usd(spent)) / \(CockpitFormatters.usd(cap))")
                    .font(.system(size: 12, weight: .semibold, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.primary(colorScheme))
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel("GCP monthly spend")
            .accessibilityValue("\(CockpitFormatters.usd(spent)) of \(CockpitFormatters.usd(cap))")
            QuietProgressBar(
                fraction: frac,
                tint: spent >= cap ? HudInk.critical(colorScheme) : HudInk.primary(colorScheme).opacity(0.85),
                height: 5.5
            )
            HStack {
                if let bq {
                    if let err = bq.error {
                        Text("BigQuery error: \(err)")
                            .font(.system(size: 11))
                            .foregroundStyle(HudInk.warning(colorScheme))
                            .lineLimit(1)
                    } else if bq.netUusd <= 0 && bq.grossUusd > 0 {
                        Text("$0.00 out-of-pocket (covered by credits)")
                            .font(.system(size: 11))
                            .foregroundStyle(HudInk.secondary(colorScheme))
                            .lineLimit(1)
                    } else {
                        Text("Net \(CockpitFormatters.usd(bq.netUusd)) · Credits \(CockpitFormatters.usd(bq.creditsUusd))")
                            .font(.system(size: 11, design: .monospaced).monospacedDigit())
                            .foregroundStyle(HudInk.secondary(colorScheme))
                            .lineLimit(1)
                    }
                } else if store.selectedAccount != nil {
                    Text("No BigQuery table configured for this account")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                } else {
                    Text("Waiting for BigQuery export")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                }
                Spacer()
                Text("\(CockpitFormatters.usd(hourly))/hr")
                    .font(.system(size: 11, design: .monospaced).monospacedDigit())
                    .foregroundStyle(HudInk.muted(colorScheme))
            }

            if store.selectedAccount == nil && store.enabledAccounts.count > 1 {
                let splitLine = store.enabledAccounts
                    .filter { $0.duplicateOfProfileId == nil }
                    .map { "\($0.profile.shortCode) \(CockpitFormatters.usdCompact($0.gcpSpentUusd))/\(CockpitFormatters.usdCompact($0.gcpActiveCapUusd))" }
                    .joined(separator: "  ·  ")
                if !splitLine.isEmpty {
                    Text(splitLine)
                        .font(.system(size: 11, design: .monospaced).monospacedDigit())
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                }
            }
        }
    }

    @ViewBuilder
    private func colabUsageSection(_ snap: CockpitSnapshot?) -> some View {
        let connected = store.daemonConnected && (snap?.daemonConnected ?? false)
        let selectedAcct = store.selectedAccount
        let singleMonitor = selectedAcct.map { $0.monitor ?? $0.colabApi?.monitor } ?? snap?.colabApi?.monitor
        let isFleetMulti = (selectedAcct == nil && store.enabledAccounts.count > 1)

        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(selectedAcct.map { "Colab · \($0.profile.alias)" } ?? "Colab")
                    .font(.system(size: 13, weight: .semibold))
                Spacer()
                if store.daemonConnected {
                    QuietCapsuleButton(
                        title: "Refresh",
                        isDisabled: store.isBusyAction,
                        help: selectedAcct.map { "Check \($0.profile.alias) Colab account only" } ?? "Check all Colab accounts"
                    ) {
                        store.syncTelemetry(colabOnly: true)
                    }
                    if !isFleetMulti {
                        QuietCapsuleButton(
                            title: showBalanceEditor ? "Close" : "Manual",
                            help: "Legacy diagnostic note. Not used for v4 admission."
                        ) {
                            balanceCuInput = singleMonitor?.manual.map { ColabMonitor.units($0.balanceMcu) } ?? ""
                            withAnimation(HudMotion.expand) {
                                showBalanceEditor.toggle()
                            }
                        }
                    }
                }
            }

            let colabModeTag = isFleetMulti ? "__all__" : "__single__"
            SmoothMorphLayout(activeTag: colabModeTag) {
                if isFleetMulti {
                    fleetColabOverview(connected: connected)
                        .morphBranchTag("__all__")
                        .transition(.opacity)
                } else if let snap, let monitor = singleMonitor {
                    let acctAge: UInt64 = {
                        if let obs = monitor.current(at: store.liveWallS, connected: connected)?.observedWallS
                            ?? monitor.history.first?.observedWallS,
                           store.liveWallS >= obs
                        {
                            return UInt64(store.liveWallS - obs)
                        }
                        return store.effectiveLedgerAgeS
                    }()
                    ColabPanel(
                        snapshot: snap,
                        monitor: monitor,
                        connected: connected,
                        age: acctAge,
                        now: store.liveWallS,
                        profile: selectedAcct?.profile,
                        floorMcu: selectedAcct?.colabFloorMcu,
                        duplicateOf: selectedAcct?.duplicateOfProfileId
                    )
                    .morphBranchTag("__single__")
                    .transition(.opacity)
                } else {
                    Text("No account data")
                        .font(.system(size: 12))
                        .morphBranchTag("__single__")
                        .transition(.opacity)
                }
            }
            .clipped()

            if !isFleetMulti {
                AccordionReveal(isExpanded: showBalanceEditor) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Legacy diagnostic note · not used for launch admission")
                            .font(.system(size: 11))
                            .foregroundStyle(HudInk.muted(colorScheme))
                        HStack(spacing: 6) {
                            TextField("Note balance in CU", text: $balanceCuInput)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 12, design: .monospaced))
                                .accessibilityLabel("Legacy balance note in compute units")
                            QuietCapsuleButton(title: "Save note", help: "Save a legacy diagnostic note") {
                                if store.recordBalance(cuText: balanceCuInput) {
                                    withAnimation(HudMotion.expand) {
                                        showBalanceEditor = false
                                    }
                                    balanceCuInput = ""
                                }
                            }
                        }
                    }
                    .padding(.top, 2)
                }
            }
        }
    }

    @ViewBuilder
    private func fleetColabOverview(connected: Bool) -> some View {
        let now = store.liveWallS
        let accounts = store.enabledAccounts
        let freshReadings: [(AccountSnapshotView, AccountReading)] = accounts.compactMap { acct in
            guard acct.duplicateOfProfileId == nil,
                  let reading = (acct.monitor ?? acct.colabApi?.monitor)?.current(at: now, connected: connected)
            else { return nil }
            return (acct, reading)
        }
        let fleetMcu = freshReadings.reduce(Int64(0)) { $0 + $1.1.balanceMcu }
        let fleetRate = freshReadings.reduce(Int64(0)) { $0 + $1.1.rateMcuH }
        let fleetAssign = freshReadings.reduce(UInt32(0)) { $0 + $1.1.activeAssignments }
        let missingAccount = accounts.first { acct in
            let issue = (acct.monitor ?? acct.colabApi?.monitor)?.check?.issue
            return issue == "credentials_missing" || issue == "rejected"
        }

        VStack(alignment: .leading, spacing: 6) {
            if !freshReadings.isEmpty {
                HStack {
                    Text("\(ColabMonitor.units(fleetMcu)) CU")
                        .font(.system(size: 12, weight: .semibold, design: .monospaced).monospacedDigit())
                        .foregroundStyle(HudInk.primary(colorScheme))
                    Spacer()
                    Text("\(ColabMonitor.units(fleetRate)) CU/h")
                        .font(.system(size: 12, design: .monospaced).monospacedDigit())
                        .foregroundStyle(fleetRate > 0 ? HudInk.accent(colorScheme) : HudInk.secondary(colorScheme))
                    Spacer()
                    Text(fleetAssign == 1 ? "1 assignment" : "\(fleetAssign) assignments")
                        .font(.system(size: 12))
                        .foregroundStyle(HudInk.secondary(colorScheme))
                }
            } else {
                Text("No verified Google balance yet")
                    .font(.system(size: 12))
                    .foregroundStyle(HudInk.warning(colorScheme))
            }

            VStack(alignment: .leading, spacing: 3) {
                ForEach(accounts) { acct in
                    accountSummaryRow(acct, now: now, connected: connected)
                }
            }

            if let missing = missingAccount {
                Text("Enroll \(missing.profile.alias): ultra account auth \(missing.profile.shortCode)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .textSelection(.enabled)
                    .lineLimit(1)
            }
        }
    }

    private func accountSummaryRow(_ acct: AccountSnapshotView, now: Int64, connected: Bool) -> some View {
        let mon = acct.monitor ?? acct.colabApi?.monitor
        let cur = mon?.current(at: now, connected: connected)
        let dotTone: SemanticTone
        let outlined: Bool
        let rightValue: String
        let valueColor: Color

        if acct.duplicateOfProfileId != nil {
            dotTone = .warning
            outlined = false
            rightValue = "Duplicate account"
            valueColor = HudInk.warning(colorScheme)
        } else if let cur {
            let floorHit = cur.balanceMcu <= acct.colabFloorMcu
            dotTone = floorHit ? .critical : (cur.rateMcuH > 0 ? .active : .neutral)
            outlined = false
            let rateSuffix = cur.rateMcuH > 0 ? " · \(CockpitFormatters.cuRate(cur.rateMcuH))" : ""
            rightValue = "\(ColabMonitor.units(cur.balanceMcu)) CU\(rateSuffix)"
            valueColor = floorHit ? HudInk.critical(colorScheme) : HudInk.primary(colorScheme)
        } else if let issue = mon?.check?.issue {
            dotTone = .warning
            outlined = true
            rightValue = ColabCheck.reason(issue)
            valueColor = HudInk.warning(colorScheme)
        } else {
            dotTone = .muted
            outlined = true
            rightValue = "Unchecked"
            valueColor = HudInk.muted(colorScheme)
        }

        let isHovered = (hoveredAccountId == acct.profile.profileId)
        return Button {
            withAnimation(HudMotion.tabSwitch) {
                store.selectedAccountId = acct.profile.profileId
            }
        } label: {
            HStack(spacing: 6) {
                QuietStatusDot(color: toneColor(dotTone), size: 6, outlined: outlined)
                Text(acct.profile.alias)
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(HudInk.primary(colorScheme))
                    .lineLimit(1)
                Text(acct.profile.shortCode)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(HudInk.muted(colorScheme))
                Spacer(minLength: 4)
                Text(rightValue)
                    .font(.system(size: 11, weight: cur != nil ? .medium : .regular, design: .monospaced).monospacedDigit())
                    .foregroundStyle(valueColor)
                    .lineLimit(1)
                Image(systemName: "chevron.right")
                    .font(.system(size: 9.5, weight: .semibold))
                    .foregroundStyle(isHovered ? HudInk.secondary(colorScheme) : HudInk.muted(colorScheme))
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 3.5)
            .background(
                Color.primary.opacity(
                    isHovered
                        ? (colorScheme == .dark ? 0.11 : 0.08)
                        : (colorScheme == .dark ? 0.05 : 0.035)
                ),
                in: RoundedRectangle(cornerRadius: 6, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.985))
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hoveredAccountId = isOver ? acct.profile.profileId : (hoveredAccountId == acct.profile.profileId ? nil : hoveredAccountId)
            }
        }
        .help("Inspect \(acct.profile.alias) runtimes, balance history & manual notes")
    }

    // MARK: - Tab 2: Services (Local Loopback + GCP Billed Services + Flow)

    private func servicesTab(_ snap: CockpitSnapshot?) -> some View {
        let svcs = snap?.localServices ?? []
        let svcsUp = svcs.filter { $0.ok }.count
        let failingChecks = (snap?.doctor.checks ?? []).filter { !$0.ok }
        let bq = store.scopedGcpBilling
        let nonZeroServices = store.nonZeroGcpServices

        return VStack(alignment: .leading, spacing: 11) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    Text("Local Services")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(HudInk.primary(colorScheme))
                    Text("\(svcsUp)/\(svcs.count) running")
                        .font(.system(size: 11, design: .monospaced).monospacedDigit())
                        .foregroundStyle((svcs.isEmpty || svcsUp == svcs.count) ? HudInk.secondary(colorScheme) : HudInk.critical(colorScheme))
                    Spacer(minLength: 4)
                    QuietCapsuleButton(
                        title: "Doctor",
                        isDisabled: !store.daemonConnected || store.isBusyAction,
                        help: "Run read-only Mac security and loopback checks"
                    ) {
                        store.runDoctor()
                    }
                }

                if svcs.isEmpty {
                    Text("No local services probed yet")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                } else {
                    VStack(alignment: .leading, spacing: 5) {
                        ForEach(svcs) { svc in
                            HStack(spacing: 7) {
                                QuietStatusDot(
                                    color: svc.ok ? HudInk.primary(colorScheme) : HudInk.critical(colorScheme),
                                    size: 6
                                )
                                Text(CockpitFormatters.serviceShortName(svc.label))
                                    .font(.system(size: 12, weight: .medium))
                                    .foregroundStyle(HudInk.primary(colorScheme))
                                    .lineLimit(1)
                                Text(CockpitFormatters.serviceShortPort(svc.endpoint))
                                    .font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(HudInk.muted(colorScheme))
                                Spacer(minLength: 4)
                                let statusVal = svc.ok ? (svc.latencyMs.map { "\($0) ms" } ?? "Running") : "Offline"
                                Text(statusVal)
                                    .font(.system(size: 11, design: .monospaced).monospacedDigit())
                                    .foregroundStyle(svc.ok ? HudInk.secondary(colorScheme) : HudInk.critical(colorScheme))
                            }
                        }
                    }
                }

                if !failingChecks.isEmpty {
                    VStack(alignment: .leading, spacing: 3) {
                        ForEach(failingChecks) { chk in
                            HStack(spacing: 6) {
                                QuietStatusDot(color: HudInk.warning(colorScheme), size: 5.5)
                                Text("\(chk.category): \(chk.summary)")
                                    .font(.system(size: 11))
                                    .foregroundStyle(HudInk.warning(colorScheme))
                                    .lineLimit(1)
                                Spacer(minLength: 0)
                            }
                        }
                    }
                    .padding(.top, 2)
                } else if let doc = snap?.doctor, !doc.checks.isEmpty {
                    let passedDoc = doc.checks.filter { $0.ok }.count
                    Text("Mac security & loopback: \(passedDoc)/\(doc.checks.count) checks passed")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                }
            }

            HairlineDivider()

            VStack(alignment: .leading, spacing: 5.5) {
                HStack {
                    Text("GCP Billed Services")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(HudInk.primary(colorScheme))
                    Spacer()
                    if let bq {
                        Text(CockpitFormatters.invoiceMonthLabel(bq.invoiceMonth))
                            .font(.system(size: 11))
                            .foregroundStyle(HudInk.muted(colorScheme))
                    }
                }

                if nonZeroServices.isEmpty {
                    Text("No billed services this month")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                } else {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(nonZeroServices.prefix(3)) { svc in
                            HStack {
                                Text(svc.serviceName)
                                    .font(.system(size: 12))
                                    .foregroundStyle(HudInk.secondary(colorScheme))
                                    .lineLimit(1)
                                Spacer(minLength: 4)
                                Text(CockpitFormatters.usd(svc.grossUusd))
                                    .font(.system(size: 12, weight: .medium, design: .monospaced).monospacedDigit())
                                    .foregroundStyle(HudInk.primary(colorScheme))
                            }
                        }
                    }
                }

                if let a = snap?.allowances {
                    let vCap = store.selectedAccount?.flowVideoCap ?? a.flowVideoCap
                    let mCap = store.selectedAccount?.flowMusicCap ?? a.flowMusicCap
                    HairlineDivider().padding(.vertical, 2)
                    HStack {
                        Text("Google Flow Quota")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(HudInk.primary(colorScheme))
                        Spacer(minLength: 4)
                        Text("Video \(a.flowVideoUsed)/\(CockpitFormatters.commaInt(vCap)) · Music \(a.flowMusicUsed)/\(CockpitFormatters.commaInt(mCap))")
                            .font(.system(size: 11, design: .monospaced).monospacedDigit())
                            .foregroundStyle(HudInk.secondary(colorScheme))
                    }
                }
            }
        }
    }

    // MARK: - Tab 3: Checks (Option 3A — Plain-English Grouped Health, Zero Scrollbars)

    private struct CheckDisplayItem: Identifiable {
        let id: String
        let title: String
        let subtitle: String
        let statusLabel: String
        let dotColor: Color
        let outlinedDot: Bool
        let statusColor: Color
        let detailText: String
    }

    private func checksTab(_ snap: CockpitSnapshot?) -> some View {
        let macItems = buildMacChecks(snap)
        let colabItems = buildColabChecks()
        let colabPassed = store.colabSafetyGates.filter { $0.status == .pass }.count
        let colabFailed = store.colabSafetyGates.filter { $0.status == .fail }.count
        let colabTotal = store.colabSafetyGates.isEmpty ? 9 : store.colabSafetyGates.count
        let selectedItem = (macItems + colabItems).first { $0.id == selectedCheckId }

        return VStack(alignment: .leading, spacing: 9) {
            HStack(spacing: 6) {
                Text("This Mac")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                Spacer(minLength: 4)
                QuietCapsuleButton(
                    title: "Re-check",
                    isDisabled: !store.daemonConnected || store.isBusyAction,
                    help: "Re-run Mac CLI, vector & doctor checks"
                ) {
                    store.runProbes()
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                ForEach(macItems) { item in
                    checkRow(item, titleSize: 12)
                }
            }

            HairlineDivider()

            VStack(alignment: .leading, spacing: 4) {
                Button {
                    withAnimation(HudMotion.expand) {
                        showColabDrills.toggle()
                    }
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(HudInk.secondary(colorScheme))
                            .frame(width: 11)
                            .rotationEffect(.degrees(showColabDrills ? 90 : 0))
                        Text("Colab GPU Safety Drills")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(HudInk.primary(colorScheme))
                        Spacer(minLength: 4)
                        Text(colabFailed > 0 ? "\(colabFailed) failed" : "\(colabPassed)/\(colabTotal) verified")
                            .font(.system(size: 11, weight: .medium, design: .monospaced).monospacedDigit())
                            .foregroundStyle(colabFailed > 0 ? HudInk.critical(colorScheme) : HudInk.secondary(colorScheme))
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(QuietPressButtonStyle(pressedScale: 0.99))

                Text("Only needed before launching unattended Colab GPU/TPU jobs.")
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .lineLimit(1)

                if store.enabledAccounts.count > 1 {
                    let gateSummary = store.enabledAccounts.map { acct in
                        let status = (acct.g1Passed && acct.g11Passed)
                            ? "unlocked"
                            : (acct.g1Passed ? "G11 pending" : (acct.g11Passed ? "G1 pending" : "G1/G11 pending"))
                        return "\(acct.profile.shortCode): \(status)"
                    }.joined(separator: "  ·  ")
                    Text("Per-account launch unlock · \(gateSummary)")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                }

                AccordionReveal(isExpanded: showColabDrills) {
                    if colabItems.isEmpty {
                        Text("No Colab safety drill records yet.")
                            .font(.system(size: 11))
                            .foregroundStyle(HudInk.muted(colorScheme))
                            .padding(.top, 3)
                    } else {
                        VStack(alignment: .leading, spacing: 2.5) {
                            ForEach(colabItems) { item in
                                checkRow(item, titleSize: 11)
                            }
                        }
                        .padding(.top, 3)
                    }
                }
            }

            HairlineDivider()

            if let sel = selectedItem {
                VStack(alignment: .leading, spacing: 2.5) {
                    HStack {
                        Text("\(sel.title) · \(sel.statusLabel)")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(sel.statusColor)
                        Spacer()
                    }
                    Text(sel.detailText)
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.secondary(colorScheme))
                        .lineLimit(3)
                        .fixedSize(horizontal: false, vertical: true)
                }
            } else {
                Text("Click any check to see what it verifies.")
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.muted(colorScheme))
            }
        }
    }

    private func buildMacChecks(_ snap: CockpitSnapshot?) -> [CheckDisplayItem] {
        let gateById = Dictionary(store.macLocalGates.map { ($0.gateId, $0) }, uniquingKeysWith: { first, _ in first })
        var items: [CheckDisplayItem] = []

        // 1. Antigravity Quota CLI (G12 + agyQuota)
        let g12 = gateById["G12"]
        let g12Info = CockpitFormatters.gatePlainInfo("G12")
        let agyOk = (g12?.status == .pass) || (snap?.agyQuota?.ok == true)
        let agyFail = (g12?.status == .fail) || (snap?.agyQuota?.ok == false)
        let agyVersion = (snap?.agyQuota?.ok == true) ? "agy \(snap?.agyQuota?.cliVersion ?? "")" : ""
        items.append(
            CheckDisplayItem(
                id: "mac-G12",
                title: g12Info.title,
                subtitle: agyVersion,
                statusLabel: agyFail ? "Failed" : (agyOk ? "Ready" : "Not run"),
                dotColor: agyFail ? HudInk.critical(colorScheme) : (agyOk ? HudInk.primary(colorScheme) : HudInk.muted(colorScheme)),
                outlinedDot: !agyOk && !agyFail,
                statusColor: agyFail ? HudInk.critical(colorScheme) : (agyOk ? HudInk.primary(colorScheme) : HudInk.muted(colorScheme)),
                detailText: g12.map { "\(g12Info.purpose) (\($0.evidenceSummary))" } ?? g12Info.purpose
            )
        )

        // 2. Mac Security & Loopback (Host Doctor)
        let doc = snap?.doctor
        let docTotal = doc?.checks.count ?? 0
        let docPassed = doc?.checks.filter { $0.ok }.count ?? 0
        let docOk = (doc?.allPassed == true) && docTotal > 0
        let docWarn = (doc?.allPassed == false)
        let docFailSummary = doc?.checks.first(where: { !$0.ok })?.summary ?? "Review needed in Services → Doctor."
        let docDetail = docOk
            ? "All \(docTotal) credential, loopback network & CLI toolchain checks passed."
            : (docWarn ? "Needs review: \(docFailSummary)" : "Waiting for initial host doctor scan.")
        items.append(
            CheckDisplayItem(
                id: "mac-doctor",
                title: "Mac Security & Loopback",
                subtitle: docTotal > 0 ? "\(docPassed)/\(docTotal)" : "",
                statusLabel: docWarn ? "Review" : (docOk ? "Ready" : "Pending"),
                dotColor: docWarn ? HudInk.warning(colorScheme) : (docOk ? HudInk.primary(colorScheme) : HudInk.muted(colorScheme)),
                outlinedDot: !docOk && !docWarn,
                statusColor: docWarn ? HudInk.warning(colorScheme) : (docOk ? HudInk.primary(colorScheme) : HudInk.muted(colorScheme)),
                detailText: docDetail
            )
        )

        // 3 & 4. Local compression (zstd, G9) & Python vector ext (sqlite_vec, G10)
        for gateId in ["G9", "G10"] {
            let gate = gateById[gateId]
            let info = CockpitFormatters.gatePlainInfo(gateId)
            let status = gate?.status ?? .pending
            let statusWord: String
            let color: Color
            let outlined: Bool
            switch status {
            case .pass:
                statusWord = "Ready"
                color = HudInk.primary(colorScheme)
                outlined = false
            case .fail:
                statusWord = "Failed"
                color = HudInk.critical(colorScheme)
                outlined = false
            case .stale:
                statusWord = "Stale"
                color = HudInk.warning(colorScheme)
                outlined = false
            case .pending:
                statusWord = "Optional"
                color = HudInk.muted(colorScheme)
                outlined = true
            }
            let detail = gate.map { "\(info.purpose) (\($0.evidenceSummary))" } ?? info.purpose
            items.append(
                CheckDisplayItem(
                    id: "mac-\(gateId)",
                    title: info.title,
                    subtitle: "",
                    statusLabel: statusWord,
                    dotColor: color,
                    outlinedDot: outlined,
                    statusColor: color,
                    detailText: detail
                )
            )
        }

        return items
    }

    private func buildColabChecks() -> [CheckDisplayItem] {
        store.colabSafetyGates.map { gate in
            let info = CockpitFormatters.gatePlainInfo(gate.gateId)
            let statusWord: String
            let color: Color
            let outlined: Bool
            let detail: String
            switch gate.status {
            case .pass:
                statusWord = "Verified"
                color = HudInk.primary(colorScheme)
                outlined = false
                detail = "\(info.purpose) (\(gate.evidenceSummary))"
            case .fail:
                statusWord = "Failed"
                color = HudInk.critical(colorScheme)
                outlined = false
                detail = "\(info.purpose) (\(gate.evidenceSummary))"
            case .stale:
                statusWord = "Stale"
                color = HudInk.warning(colorScheme)
                outlined = false
                detail = "\(info.purpose) (Re-verify before Colab run.)"
            case .pending:
                statusWord = "Not run"
                color = HudInk.muted(colorScheme)
                outlined = true
                detail = "\(info.purpose) Run before launching Colab GPUs."
            }
            return CheckDisplayItem(
                id: "colab-\(gate.gateId)",
                title: info.title,
                subtitle: gate.gateId,
                statusLabel: statusWord,
                dotColor: color,
                outlinedDot: outlined,
                statusColor: color,
                detailText: detail
            )
        }
    }

    private func checkRow(_ item: CheckDisplayItem, titleSize: CGFloat) -> some View {
        let isSelected = (selectedCheckId == item.id)
        let isHovered = (hoveredCheckId == item.id && !isSelected)
        return Button {
            withAnimation(HudMotion.expand) {
                selectedCheckId = isSelected ? nil : item.id
            }
        } label: {
            HStack(spacing: 7) {
                QuietStatusDot(
                    color: item.dotColor,
                    size: titleSize >= 12 ? 6.5 : 5.5,
                    outlined: item.outlinedDot
                )
                Text(item.title)
                    .font(.system(size: titleSize, weight: isSelected ? .semibold : .medium))
                    .foregroundStyle(item.outlinedDot ? HudInk.secondary(colorScheme) : HudInk.primary(colorScheme))
                    .lineLimit(1)
                if !item.subtitle.isEmpty {
                    Text(item.subtitle)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                }
                Spacer(minLength: 4)
                Text(item.statusLabel)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(item.statusColor)
            }
            .padding(.horizontal, 6)
            .padding(.vertical, titleSize >= 12 ? 3.5 : 2.5)
            .background(
                isSelected
                    ? Color.primary.opacity(colorScheme == .dark ? 0.14 : 0.10)
                    : (isHovered ? Color.primary.opacity(colorScheme == .dark ? 0.07 : 0.05) : Color.clear),
                in: RoundedRectangle(cornerRadius: 6, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.985))
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hoveredCheckId = isOver ? item.id : (hoveredCheckId == item.id ? nil : hoveredCheckId)
            }
        }
    }

    // MARK: - Footer Bar

    private var footerBar: some View {
        HStack(spacing: 6) {
            HudTabSwitch(selection: $store.activeTab)

            Spacer(minLength: 4)

            FooterTextButton(
                title: "Pin",
                isActive: store.isPinned,
                help: store.isPinned ? "Unpin HUD back to menu bar" : "Pin HUD floating on desktop (draggable)"
            ) {
                withAnimation(HudMotion.hover) {
                    store.isPinned.toggle()
                }
            }

            FooterTextButton(
                title: store.daemonConnected ? "Sync" : "Start",
                help: store.daemonConnected
                    ? "Sync live telemetry via ultra-daemon"
                    : "Start local.ultra-cockpit.daemon LaunchAgent"
            ) {
                if store.daemonConnected {
                    store.syncTelemetry()
                } else {
                    store.startDaemon()
                }
            }

            FooterTextButton(
                title: "Quit",
                help: "Quit Ultra Cockpit"
            ) {
                NSApp.terminate(nil)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8.5)
        .background(Color.primary.opacity(colorScheme == .dark ? 0.06 : 0.04))
    }

    // MARK: - Color Mapping

    private func toneColor(_ tone: SemanticTone) -> Color {
        switch tone {
        case .neutral: return HudInk.primary(colorScheme)
        case .muted: return HudInk.muted(colorScheme)
        case .active: return HudInk.accent(colorScheme)
        case .warning: return HudInk.warning(colorScheme)
        case .critical: return HudInk.critical(colorScheme)
        }
    }

    private func leaseDotColor(_ state: LeaseState) -> Color {
        switch state {
        case .active, .starting, .reserved:
            return HudInk.accent(colorScheme)
        case .unknown, .stopRequested, .releaseConfirmed, .settling:
            return HudInk.warning(colorScheme)
        case .released, .voided:
            return HudInk.muted(colorScheme)
        }
    }
}
