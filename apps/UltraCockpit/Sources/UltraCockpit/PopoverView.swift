import AppKit
import SwiftUI
import UltraCockpitCore

/// One flat translucent surface, `376 pt` wide inside a `16 pt` gutter.
/// The header with its Stop controls and the footer stay in place. The body between them scrolls.
/// Type scale `13 / 12 / 11 pt`, tabular numbers, 1 pt rules.
struct PopoverView: View {
    @Bindable var store: CockpitStore
    var onOpenControlCentre: (() -> Void)? = nil
    var onContentSizeChange: ((CGSize) -> Void)? = nil

    @State private var selectedCheckId: String? = nil
    @State private var showColabDrills: Bool = false
    @State private var hoveredAccountId: String? = nil
    @State private var hoveredCheckId: String? = nil
    /// The lease set of an open Stop All confirmation.
    @State private var frozenStopAll: FrozenStopAll? = nil
    @State private var bodyScroll = ScrollPosition(edge: .top)
    /// The body has no scroll bar, so the footer says when it holds more.
    @State private var hasMoreBelow = false
    @Environment(\.colorScheme) private var colorScheme

    private static let gutter: CGFloat = 16
    private static let width: CGFloat = 376

    var body: some View {
        HudColumn(maxHeight: store.hudMaxHeight - 2 * Self.gutter) {
            pinnedHeader
            telemetryBody
            footerBar
        }
        .frame(width: Self.width)
        .hudSurface()
        // Clear outer gutter so that the rim never clips
        .padding(Self.gutter)
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGSize.self) { proxy in
            proxy.size
        } action: { newSize in
            onContentSizeChange?(newSize)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(Color.clear)
        .animation(HudMotion.tabSwitch, value: store.statusBanner != nil)
        .onChange(of: store.isPanelVisible) { _, open in
            if !open {
                selectedCheckId = nil
                showColabDrills = false
                frozenStopAll = nil
                bodyScroll.scrollTo(edge: .top)
            }
        }
        .onChange(of: store.activeTab) { _, _ in
            bodyScroll.scrollTo(edge: .top)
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
                monitor = account.scopedMonitor
            } else {
                monitor = snapshot.accounts.isEmpty ? snapshot.colabApi?.monitor : nil
            }
            return monitor?.current(at: store.liveWallS, connected: store.daemonConnected) == nil
        }
        return atRisk ? "A running or stopping lease has no current Colab observation." : nil
    }

    // MARK: - Pinned Header

    /// The alert, the notices, the open runtimes and their Stop controls. This part never scrolls.
    private var pinnedHeader: some View {
        VStack(spacing: 0) {
            if let alert = store.persistentStopAlert {
                stopAlertSection(alert)
                HairlineDivider()
            }
            if let risk = riskMessage {
                noticeRow(risk, rule: HudInk.warning(colorScheme))
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel("Risk alert")
                    .accessibilityValue(risk)
                HairlineDivider()
            }
            if let banner = store.statusBanner {
                noticeRow(banner, rule: nil)
                    .transition(.opacity)
                HairlineDivider()
            }

            operationsSection
            HairlineDivider()

            if store.accountScopeOptions.count > 1 {
                AccountScopeSwitch(
                    options: store.accountScopeOptions,
                    selection: $store.selectedAccountId
                )
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                HairlineDivider()
            }
        }
    }

    // MARK: - Transient and Risk Notices

    private func noticeRow(_ text: String, rule: Color?) -> some View {
        HStack(spacing: 8) {
            if let rule {
                Rectangle()
                    .fill(rule)
                    .frame(width: 2)
                    .accessibilityHidden(true)
            }
            Text(text)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(HudInk.primary(colorScheme))
                .lineLimit(3)
                .fixedSize(horizontal: false, vertical: true)
                .help(text)
            Spacer(minLength: 0)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
    }

    // MARK: - Persistent Stop Alert & Emergency Stop

    /// No timer removes this. Only a resolved condition or Dismiss does.
    private func stopAlertSection(_ message: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Rectangle()
                .fill(HudInk.critical(colorScheme))
                .frame(width: 2)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                HStack {
                    Text("Stop alert")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(HudInk.critical(colorScheme))
                        .accessibilityAddTraits(.isHeader)
                    Spacer()
                    HairlineButton(title: "Dismiss", help: "Close this alert. It returns if the condition changes.") {
                        store.dismissStopAlert()
                    }
                    .accessibilityLabel("Dismiss stop alert")
                }
                // The full text stays in the tooltip, in VoiceOver and in the Control Centre.
                Text(message)
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.primary(colorScheme))
                    .textSelection(.enabled)
                    .lineLimit(frozenStopAll == nil ? 6 : 2)
                    .fixedSize(horizontal: false, vertical: true)
                    .help(message)
                    .accessibilityLabel("Stop alert")
                    .accessibilityValue(message)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
    }

    private func runtimeRow(_ lease: RuntimeLeaseV4View) -> some View {
        let code = store.snapshot?.accounts.first { $0.id == lease.profile_id }?.profile.shortCode ?? lease.profile_id
        let prefix = store.selectedAccount == nil ? "\(code) · " : ""
        let stop = RuntimeStopStatus(lease, store: store)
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
                    .fixedSize()
                Text(stop.issue == nil ? lease.owner_id : "\(lease.owner_id) · \(lease.job_label)")
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.secondary(colorScheme))
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help("\(lease.owner_id) · \(lease.job_label)")
                Spacer(minLength: 4)
                Text(CockpitFormatters.cuRateExact(lease.rate_max_mcu_h))
                    .font(.system(size: 12, weight: .medium).monospacedDigit())
                    .foregroundStyle(HudInk.primary(colorScheme))
                    .fixedSize()
            }
            .accessibilityElement(children: .combine)
            // The state and the reservation never shorten. Only the job label does.
            HStack(spacing: 5) {
                if let warning = stop.warning {
                    Text(warning)
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(HudInk.warning(colorScheme))
                } else {
                    Text(lease.state.shortLabel)
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(HudInk.primary(colorScheme))
                        .fixedSize()
                    Text("· \(lease.job_label)")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                        .help(lease.job_label)
                }
                Text("· \(stop.issue == nil ? "Reserved " : "")\(CC.cu(lease.reserved_mcu)) CU")
                    .font(.system(size: 11).monospacedDigit())
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .fixedSize()
                    .accessibilityLabel("Reserved \(CC.cu(lease.reserved_mcu)) CU")
                Spacer(minLength: 4)
                HairlineButton(
                    title: stop.buttonTitle,
                    tint: HudInk.critical(colorScheme),
                    isDisabled: stop.inFlight || lease.release_confirmed_wall_s != nil,
                    help: "Stop this runtime now. No Touch ID."
                ) {
                    store.stopSelected(leaseIds: [lease.lease_id], reason: "Operator stop from the menu bar")
                }
                .accessibilityLabel("\(stop.buttonTitle), \(hardware) runtime of \(lease.owner_id)")
            }
        }
    }

    @ViewBuilder
    private func stopAllBlock(_ snap: CockpitSnapshot) -> some View {
        let gceLeases = store.gceStatus?.gce_leases ?? []
        if let frozen = frozenStopAll {
            let drift = SafetyEngine.stopAllDrift(frozen, snap, gceLeases: gceLeases)
            VStack(alignment: .leading, spacing: 4) {
                Text("Stop these \(frozen.leaseIds.count) runtime(s) in all accounts?")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                    .accessibilityAddTraits(.isHeader)
                if frozen.lines.count > 4 {
                    ScrollView { stopAllLines(frozen) }
                        .frame(height: 112)
                } else {
                    stopAllLines(frozen)
                }
                if !drift.isEmpty {
                    Text("The open runtimes changed. Review them again.")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(HudInk.warning(colorScheme))
                } else if store.gceStatus == nil {
                    Text("GCE status unavailable — refresh before Stop All.")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(HudInk.warning(colorScheme))
                }
                HStack(spacing: 6) {
                    Spacer()
                    HairlineButton(title: "Cancel", help: "Send no stop") {
                        frozenStopAll = nil
                    }
                    if !store.daemonConnected {
                        Text("Reconnect to confirm").font(CC.note)
                    } else if store.gceStatus == nil {
                        HairlineButton(title: "Refresh GCE", help: "Fetch live GCE status") {
                            Task { _ = await store.refreshGceStatus() }
                        }
                    } else if store.canConfirmStopAll && drift.isEmpty {
                        HairlineButton(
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
                        HairlineButton(title: "Review again", help: "Freeze the current list") {
                            frozenStopAll = SafetyEngine.freezeStopAll(snap, gceLeases: gceLeases)
                        }
                    }
                }
            }
        } else {
            // One row, with the two buttons apart.
            HStack {
                HairlineButton(
                    title: "Stop All…",
                    tint: HudInk.critical(colorScheme),
                    help: "Show each open runtime, then stop them"
                ) {
                    frozenStopAll = SafetyEngine.freezeStopAll(snap, gceLeases: gceLeases)
                }
                Spacer()
                controlCentreButton
            }
        }
    }

    private func stopAllLines(_ frozen: FrozenStopAll) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(frozen.lines, id: \.self) { line in
                Text(line)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(HudInk.secondary(colorScheme))
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var controlCentreButton: some View {
        Button { onOpenControlCentre?() } label: {
            Label("Control Centre", systemImage: "arrow.up.left.and.arrow.down.right")
        }
        .buttonStyle(PanelToolbarButtonStyle(ink: HudInk.accent(colorScheme)))
        .modifier(PanelToolbarGlass())
        .help("Expand the Control Centre (⌘O)")
        .keyboardShortcut("o", modifiers: .command)
        .accessibilityHint("Runtimes, launch, budgets and accounts.")
    }

    // MARK: - Status Header & Active Compute Lanes

    private var operationsSection: some View {
        let header = store.hudHeader
        let snap = store.snapshot
        let connected = store.daemonConnected && (snap?.daemonConnected ?? false)
        let sublineText = connected ? header.subline : "Check the daemon connection."
        let sublineColor: Color
        switch header.tone {
        case .critical, .warning:
            sublineColor = HudInk.warning(colorScheme)
        case .neutral, .muted, .active:
            sublineColor = HudInk.secondary(colorScheme)
        }
        let hasOpenRuntimes = snap.map {
            !SafetyEngine.openLeaseIds($0, gceLeases: store.gceStatus?.gce_leases ?? []).isEmpty
        } ?? false
        // With no Stop All row, the Control Centre button shares the status subline.
        let buttonOnSubline = !hasOpenRuntimes || frozenStopAll != nil

        return VStack(alignment: .leading, spacing: 6) {
            // Dot, badge, meta and freshness are one spoken element. Sync stays a separate button.
            HStack(spacing: 6) {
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
                            .font(.system(size: 12).monospacedDigit())
                            .foregroundStyle(HudInk.secondary(colorScheme))
                            .lineLimit(1)
                    }

                    Spacer(minLength: 4)

                    if !header.syncFreshnessLabel.isEmpty {
                        Text(header.syncFreshnessLabel)
                            .font(.system(size: 11).monospacedDigit())
                            .foregroundStyle(HudInk.muted(colorScheme))
                    }
                }
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Daemon status")
                .accessibilityValue("\(header.badge). \(header.headlineMeta). \(header.syncFreshnessLabel)")

                BorderlessIconButton(
                    systemName: "arrow.clockwise",
                    isDisabled: !connected || store.isBusyAction,
                    help: "Sync live GCP, Agy, Colab & local probes",
                    accessibilityLabel: "Sync"
                ) {
                    store.syncTelemetry()
                }
            }

            // Plain-English infrastructure summary when idle; concrete fault/hold cause when alerting
            HStack(alignment: .center, spacing: 8) {
                Text(sublineText)
                    .font(.system(size: 11))
                    .foregroundStyle(sublineColor)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                    .help(connected ? sublineText : (store.lastDisconnectReason ?? sublineText))
                Spacer(minLength: 4)
                if buttonOnSubline {
                    controlCentreButton
                }
            }

            if !connected {
                HStack {
                    if !store.lastShmAgeLabel.isEmpty {
                        Text(store.lastShmAgeLabel)
                            .font(.system(size: 11).monospacedDigit())
                            .foregroundStyle(HudInk.muted(colorScheme))
                    }
                    Spacer()
                    HairlineButton(
                        title: "Start Daemon",
                        systemName: "play.fill",
                        help: "Bootstrap & start local.ultra-cockpit.daemon"
                    ) {
                        store.startDaemon()
                    }
                }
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
                        Text("\(CC.cu(scopedRate)) / \(CockpitFormatters.cuRateExact(scopedMaxRate))")
                            .font(.system(size: 11).monospacedDigit())
                            .foregroundStyle(overLimit ? HudInk.warning(colorScheme) : HudInk.secondary(colorScheme))
                    }
                    .accessibilityElement(children: .combine)
                    QuietProgressBar(
                        fraction: frac,
                        tint: overLimit ? HudInk.warning(colorScheme) : HudInk.primary(colorScheme).opacity(0.8)
                    )
                }
            }

            // Active / Non-Released Leases. Stop stays available with the last known list:
            // a lost subscription does not mean that the daemon cannot take a stop.
            if let snap, hasOpenRuntimes {
                let runtimes = snap.runtimeLeases.filter { !$0.state.isTerminal }
                let scoped = runtimes.filter { store.isInScope($0.profile_id) }
                if !connected {
                    Text("Last known runtimes")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(HudInk.warning(colorScheme))
                }
                ForEach(scoped.filter { $0.release_confirmed_wall_s == nil }, id: \.lease_id) { lease in
                    HairlineDivider()
                    runtimeRow(lease)
                }
                // A released runtime takes no stop. One line holds the count and the reserved CU.
                let released = scoped.filter { $0.release_confirmed_wall_s != nil }
                if !released.isEmpty {
                    let held = released.reduce(Int64(0)) { $0 + $1.reserved_mcu }
                    Text((released.count == 1
                        ? "1 released runtime waits for settlement"
                        : "\(released.count) released runtimes wait for settlement")
                        + " · \(CC.cu(held)) CU")
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle(HudInk.muted(colorScheme))
                }
                if scoped.count < runtimes.count {
                    Button("Show \(runtimes.count - scoped.count) more in other accounts") {
                        store.selectedAccountId = nil
                    }
                    .buttonStyle(.link)
                    .font(.system(size: 11))
                }
                let openGce = (store.gceStatus?.gce_leases ?? []).filter { !$0.state.isTerminal }
                if !openGce.isEmpty {
                    HairlineDivider()
                    Text(openGce.count == 1
                        ? "1 open GCE build: \(openGce[0].instance_name) (\(openGce[0].state.shortLabel))"
                        : "\(openGce.count) open GCE builds")
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle(HudInk.secondary(colorScheme))
                }
                stopAllBlock(snap)
            } else if snap != nil, connected, !scopedLeases.isEmpty {
                ForEach(scopedLeases) { lease in
                    HairlineDivider()
                    leaseRow(lease)
                }
            }
            if let snap, connected,
               snap.reconciliationPending
                || (snap.settlement.awaitingBalanceRefresh
                    && (SafetyEngine.remainingCooldownS(snapshot: snap, nowWallS: store.clockWallS) ?? 0) == 0)
            {
                Text(snap.settlement.label)
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.warning(colorScheme))
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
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
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.secondary(colorScheme))
                    .lineLimit(1)

                Spacer(minLength: 4)

                Text(CockpitFormatters.cuRateExact(lease.rateMaxMcuH))
                    .font(.system(size: 12, weight: .medium).monospacedDigit())
                    .foregroundStyle(HudInk.primary(colorScheme))
            }

            Text("\(lease.jobLabel) · Reserved \(CC.cu(lease.reservedMcu)) CU")
                .font(.system(size: 11).monospacedDigit())
                .foregroundStyle(HudInk.muted(colorScheme))
                .lineLimit(1)
        }
        .accessibilityElement(children: .combine)
    }

    // MARK: - Scrolling Body (Usage | Services | Checks)

    private var telemetryBody: some View {
        let snap = store.snapshot

        return ScrollView(.vertical) {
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
            .padding(.vertical, 11)
        }
        .scrollPosition($bodyScroll)
        .scrollBounceBehavior(.basedOnSize)
        // A scroll bar would take 15 pt from the right edge. The footer shows that more follows.
        .scrollIndicators(.never)
        .mask {
            if hasMoreBelow {
                VStack(spacing: 0) {
                    Color.black
                    LinearGradient(colors: [.black, .clear], startPoint: .top, endPoint: .bottom)
                        .frame(height: 14)
                }
            } else {
                Color.black
            }
        }
        .onScrollGeometryChange(for: Bool.self) { geometry in
            geometry.contentOffset.y + geometry.containerSize.height < geometry.contentSize.height - 8
        } action: { _, more in
            hasMoreBelow = more
        }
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
        let selectedAcct = store.displayedAccount
        let isInactiveSingle = (selectedAcct != nil && !store.agyIsLiveForScope)

        VStack(alignment: .leading, spacing: 6.5) {
            HStack(spacing: 6) {
                Label("Google AI Ultra quota", systemImage: "gauge.with.dots.needle.67percent")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                Spacer(minLength: 4)
                if isInactiveSingle, let acct = selectedAcct {
                    Text(store.agyScopeTag)
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                    if store.daemonConnected {
                        HairlineButton(
                            title: "Set active",
                            isDisabled: store.isBusyAction,
                            help: "Verify and tag \(acct.profile.alias) as the active signed-in agy CLI account"
                        ) {
                            store.setActiveAgyAccount(profileId: acct.profile.profileId)
                        }
                    }
                } else if let q {
                    if q.ok {
                        Text(store.agyScopeTag.isEmpty ? "agy \(q.cliVersion)" : store.agyScopeTag)
                            .font(.system(size: 11))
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
                            : HudInk.accent(colorScheme).opacity(row.isFocal ? 1 : 0.75)
                        let barTint: Color = isInactiveSingle
                            ? HudInk.muted(colorScheme).opacity(0.75)
                            : activeTint
                        let spokenReset = row.resetCountdown.map { ", resets in \($0)" } ?? ""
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
                                tint: barTint
                            )

                            Text(rightText)
                                .font(.system(size: 11, weight: (row.isFocal || lowQuota) && !isInactiveSingle ? .semibold : .medium).monospacedDigit())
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
                        .accessibilityElement(children: .ignore)
                        .accessibilityLabel(row.label)
                        .accessibilityValue(
                            "\(row.remainingPct) percent remaining\(spokenReset)"
                                + (isInactiveSingle ? ", cached" : ""))
                    }
                }
            } else if isInactiveSingle {
                Text("No cached snapshot yet — sign into agy with this account, then sync or select Set active.")
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.muted(colorScheme))
                    .lineLimit(2)
            } else {
                Text(snap?.allowances.codingWindowLabel ?? "Waiting for quota sync")
                    .font(.system(size: 12).monospacedDigit())
                    .foregroundStyle(HudInk.secondary(colorScheme))
                    .lineLimit(1)
            }

            if let inactiveLine = store.inactiveAgySummary {
                Text(inactiveLine)
                    .font(.system(size: 11).monospacedDigit())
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
                Label(store.displayedAccount.map { "GCP spend · \($0.profile.shortCode)" } ?? "GCP monthly spend", systemImage: "chart.bar")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(HudInk.primary(colorScheme))
                Spacer()
                Text("\(CockpitFormatters.usd(spent)) / \(CockpitFormatters.usd(cap))")
                    .font(.system(size: 12, weight: .semibold).monospacedDigit())
                    .foregroundStyle(HudInk.primary(colorScheme))
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel("GCP monthly spend")
            .accessibilityValue("\(CockpitFormatters.usd(spent)) of \(CockpitFormatters.usd(cap))")
            QuietProgressBar(
                fraction: frac,
                tint: spent >= cap ? HudInk.warning(colorScheme) : HudInk.primary(colorScheme).opacity(0.8)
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
                            .font(.system(size: 11).monospacedDigit())
                            .foregroundStyle(HudInk.secondary(colorScheme))
                            .lineLimit(1)
                    }
                } else if store.displayedAccount != nil {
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
                    .font(.system(size: 11).monospacedDigit())
                    .foregroundStyle(HudInk.muted(colorScheme))
            }

            if store.selectedAccount == nil && store.enabledAccounts.count > 1 {
                let splitLine = store.enabledAccounts
                    .filter { $0.duplicateOfProfileId == nil }
                    .map { "\($0.profile.shortCode) \(CockpitFormatters.usdCompact($0.gcpSpentUusd))/\(CockpitFormatters.usdCompact($0.gcpActiveCapUusd))" }
                    .joined(separator: "  ·  ")
                if !splitLine.isEmpty {
                    Text(splitLine)
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(1)
                }
            }
        }
    }

    @ViewBuilder
    private func colabUsageSection(_ snap: CockpitSnapshot?) -> some View {
        let connected = store.daemonConnected && (snap?.daemonConnected ?? false)
        let selectedAcct = store.displayedAccount
        let singleMonitor = snap?.accounts.isEmpty == true ? snap?.colabApi?.monitor : selectedAcct?.scopedMonitor
        let isFleetMulti = (selectedAcct == nil && store.enabledAccounts.count > 1)

        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Label(selectedAcct.map { "Colab · \($0.profile.alias)" } ?? "Colab", systemImage: "cpu")
                    .font(.system(size: 13, weight: .semibold))
                Spacer()
                if store.daemonConnected {
                    HairlineButton(
                        title: "Refresh",
                        isDisabled: store.isBusyAction,
                        help: selectedAcct.map { "Check \($0.profile.alias) Colab account only" } ?? "Check all Colab accounts"
                    ) {
                        store.syncTelemetry(colabOnly: true)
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
        }
    }

    @ViewBuilder
    private func fleetColabOverview(connected: Bool) -> some View {
        let now = store.liveWallS
        let accounts = store.enabledAccounts
        let freshReadings: [(AccountSnapshotView, AccountReading)] = accounts.compactMap { acct in
            guard acct.duplicateOfProfileId == nil,
                  let reading = acct.scopedMonitor?.current(at: now, connected: connected)
            else { return nil }
            return (acct, reading)
        }
        let fleetMcu = freshReadings.reduce(Int64(0)) { $0 + $1.1.balanceMcu }
        let fleetRate = freshReadings.reduce(Int64(0)) { $0 + $1.1.rateMcuH }
        let missingAccount = accounts.first { acct in
            let issue = acct.scopedMonitor?.check?.issue
            return issue == "credentials_missing" || issue == "rejected"
        }

        VStack(alignment: .leading, spacing: 6) {
            if !freshReadings.isEmpty {
                HStack {
                    Text("\(CC.cu(fleetMcu)) CU")
                        .font(.system(size: 12, weight: .semibold).monospacedDigit())
                        .foregroundStyle(HudInk.primary(colorScheme))
                    Spacer()
                    Text(CockpitFormatters.cuRateExact(fleetRate))
                        .font(.system(size: 12).monospacedDigit())
                        .foregroundStyle(HudInk.secondary(colorScheme))
                }
            } else {
                // An old reading is not the same as no reading.
                let checkedBefore = accounts.contains {
                    $0.scopedMonitor?.check?.reading != nil
                }
                Text(checkedBefore ? "No current Google balance" : "No verified Google balance yet")
                    .font(.system(size: 12))
                    .foregroundStyle(HudInk.warning(colorScheme))
            }

            VStack(alignment: .leading, spacing: 0) {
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
        let mon = acct.scopedMonitor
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
            let rateSuffix = cur.rateMcuH > 0 ? " · \(CockpitFormatters.cuRateExact(cur.rateMcuH))" : ""
            rightValue = "\(CC.cu(cur.balanceMcu)) CU\(rateSuffix)"
            valueColor = floorHit ? HudInk.warning(colorScheme) : HudInk.primary(colorScheme)
        } else if let issue = mon?.check?.issue {
            dotTone = .warning
            outlined = true
            rightValue = ColabCheck.reason(issue)
            valueColor = HudInk.warning(colorScheme)
        } else {
            dotTone = .muted
            outlined = true
            rightValue = !connected ? "Unknown" : (mon?.check == nil ? "Unchecked" : "Stale")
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
                if !acct.profile.repeatsShortCode {
                    Text(acct.profile.shortCode)
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                }
                Spacer(minLength: 4)
                Text(rightValue)
                    .font(.system(size: 11, weight: cur != nil ? .medium : .regular).monospacedDigit())
                    .foregroundStyle(valueColor)
                    .lineLimit(1)
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .accessibilityHidden(true)
                    .foregroundStyle(isHovered ? HudInk.secondary(colorScheme) : HudInk.muted(colorScheme))
            }
            .padding(.vertical, 4)
            .background(isHovered ? Color.primary.opacity(0.06) : Color.clear)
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
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle((svcs.isEmpty || svcsUp == svcs.count) ? HudInk.secondary(colorScheme) : HudInk.warning(colorScheme))
                    Spacer(minLength: 4)
                    HairlineButton(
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
                                    color: svc.ok ? HudInk.primary(colorScheme) : HudInk.warning(colorScheme),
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
                                    .font(.system(size: 11).monospacedDigit())
                                    .foregroundStyle(svc.ok ? HudInk.secondary(colorScheme) : HudInk.warning(colorScheme))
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
                                    .font(.system(size: 12, weight: .medium).monospacedDigit())
                                    .foregroundStyle(HudInk.primary(colorScheme))
                            }
                        }
                    }
                }

                if let a = snap?.allowances {
                    let vCap = store.displayedAccount?.flowVideoCap ?? a.flowVideoCap
                    let mCap = store.displayedAccount?.flowMusicCap ?? a.flowMusicCap
                    HairlineDivider().padding(.vertical, 2)
                    HStack {
                        Text("Google Flow Quota")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(HudInk.primary(colorScheme))
                        Spacer(minLength: 4)
                        Text("Video \(a.flowVideoUsed)/\(CockpitFormatters.commaInt(vCap)) · Music \(a.flowMusicUsed)/\(CockpitFormatters.commaInt(mCap))")
                            .font(.system(size: 11).monospacedDigit())
                            .foregroundStyle(HudInk.secondary(colorScheme))
                    }
                }
            }
        }
    }

    // MARK: - Tab 3: Checks (Option 3A — Plain-English Grouped Health)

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
                HairlineButton(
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
                            .font(.system(size: 11, weight: .medium).monospacedDigit())
                            .foregroundStyle(colabFailed > 0 ? HudInk.warning(colorScheme) : HudInk.secondary(colorScheme))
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
                    Text("Launch unlock · \(gateSummary)")
                        .font(.system(size: 11))
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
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
                dotColor: agyFail ? HudInk.warning(colorScheme) : (agyOk ? HudInk.primary(colorScheme) : HudInk.muted(colorScheme)),
                outlinedDot: !agyOk && !agyFail,
                statusColor: agyFail ? HudInk.warning(colorScheme) : (agyOk ? HudInk.primary(colorScheme) : HudInk.muted(colorScheme)),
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
                color = HudInk.warning(colorScheme)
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
                color = HudInk.warning(colorScheme)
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
                        .font(.system(size: 11).monospacedDigit())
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
            .background(isHovered ? Color.primary.opacity(0.06) : Color.clear)
            // A 2 pt rule marks the selected check. Its detail shows below the list.
            .overlay(alignment: .leading) {
                Rectangle()
                    .fill(isSelected ? HudInk.primary(colorScheme) : .clear)
                    .frame(width: 2)
            }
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

    /// Sync and Start Daemon are in the header, so the footer does not repeat them.
    private var footerBar: some View {
        VStack(spacing: 0) {
            HairlineDivider()
            HStack(spacing: 8) {
                Picker("Dashboard", selection: $store.activeTab) {
                    ForEach(HudTab.allCases, id: \.self) { tab in
                        Text(tab.label).tag(tab)
                    }
                }
                .labelsHidden()
                .pickerStyle(.segmented)
                .controlSize(.small)
                Spacer(minLength: 0)
                if hasMoreBelow {
                    Image(systemName: "chevron.down")
                        .font(CC.note)
                        .foregroundStyle(HudInk.muted(colorScheme))
                        .accessibilityLabel("More below")
                }
                PinPanelButton(store: store)
                Menu {
                    Button("Control Centre") { onOpenControlCentre?() }
                    Divider()
                    Button("Quit Ultra Cockpit") { NSApp.terminate(nil) }
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .accessibilityLabel("More actions")
                .help("More actions")
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
        }
    }

    // MARK: - Color Mapping

    private func toneColor(_ tone: SemanticTone) -> Color {
        switch tone {
        case .neutral, .active: return HudInk.accent(colorScheme)
        case .muted: return HudInk.muted(colorScheme)
        case .warning, .critical: return HudInk.warning(colorScheme)
        }
    }

    private func leaseDotColor(_ state: LeaseState) -> Color {
        switch state {
        case .active, .starting, .reserved:
            return store.daemonConnected ? HudInk.accent(colorScheme) : HudInk.muted(colorScheme)
        case .unknown, .stopRequested, .releaseConfirmed, .settling:
            return HudInk.warning(colorScheme)
        case .released, .voided:
            return HudInk.muted(colorScheme)
        }
    }
}
