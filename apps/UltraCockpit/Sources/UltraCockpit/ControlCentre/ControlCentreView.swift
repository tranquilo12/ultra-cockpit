import SwiftUI
import UltraCockpitCore

enum ControlCentreTab: Int, CaseIterable, Identifiable {
    case runtimes, launch, budgets, accounts

    var id: Int { rawValue }

    var title: String {
        switch self {
        case .runtimes: "Runtimes & Stop"
        case .launch: "Launch & Calibration"
        case .budgets: "Budgets & Settlements"
        case .accounts: "Accounts & Gates"
        }
    }

    var symbol: String {
        switch self {
        case .runtimes: "stop.circle"
        case .launch: "play.circle"
        case .budgets: "chart.bar"
        case .accounts: "person.crop.circle"
        }
    }
}

/// The expanded panel. The header owns the account selection, the body owns the task, and the
/// footer owns the totals and the stop that cover all accounts.
struct ControlCentreView: View {
    @Bindable var store: CockpitStore
    @State private var tab: ControlCentreTab
    @State private var scroll = ScrollPosition(edge: .top)
    @Namespace private var selection
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    private let initialSleepPolicy: SleepPolicy
    private let onCollapse: () -> Void
    @Environment(\.colorScheme) private var scheme

    /// The panel selects the first task. The offscreen renderer selects other states.
    init(
        store: CockpitStore, initialTab: ControlCentreTab = .runtimes,
        initialSleepPolicy: SleepPolicy = .stopOnSleep, onCollapse: @escaping () -> Void = {}
    ) {
        self.store = store
        _tab = State(initialValue: initialTab)
        self.initialSleepPolicy = initialSleepPolicy
        self.onCollapse = onCollapse
    }

    private var connected: Bool { store.daemonConnected && (store.snapshot?.daemonConnected ?? false) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 12) {
                titleRow
                // Before the first snapshot the accounts are unknown, and not zero.
                if store.snapshot != nil { accountRow }
                tabBar
            }
            .padding(.horizontal, 20)
            .padding(.top, 14)
            .padding(.bottom, 10)
            .background(HudInk.accent(scheme).opacity(0.045))
            CCRule()
            if let alert = store.persistentStopAlert {
                HStack(spacing: 8) {
                    CCAlert(title: "Stop alert", message: alert, maxLines: 4)
                    if tab != .runtimes {
                        Button("View runtimes") { tab = .runtimes }
                            .buttonStyle(CCButtonStyle(role: .focal))
                    }
                    Button("Dismiss") { store.dismissStopAlert() }
                        .buttonStyle(CCButtonStyle())
                        .accessibilityLabel("Dismiss stop alert")
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 10)
                CCRule()
            }
            ScrollView {
                content
                    .padding(.horizontal, 20)
                    .padding(.vertical, 16)
                    .frame(maxWidth: .infinity, alignment: .topLeading)
            }
            .scrollPosition($scroll)
            .onChange(of: tab) { scroll.scrollTo(edge: .top) }
            .panelReveal(on: tab)
            .panelReveal(on: store.selectedAccountId)
            .scrollIndicators(.automatic)
            CCRule()
            footer
                .padding(.horizontal, 20)
                .padding(.vertical, 10)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }

    // MARK: - Header

    private var titleRow: some View {
        HStack(alignment: .top, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Control Centre")
                    .font(PanelType.heading(23))
                    .foregroundStyle(HudInk.primary(scheme))
                    .accessibilityAddTraits(.isHeader)
                daemonStatus
            }
            Spacer(minLength: 8)
            PanelToolbar(store: store, onCollapse: onCollapse)
        }
    }

    private var daemonStatus: some View {
        let snapshot = store.snapshot
        let admission = snapshot?.admissionState
        let parts = connected
            ? [
                "Daemon connected",
                "Admission \(admission?.displayLabel.lowercased() ?? "unknown")",
                snapshot?.admissionReason ?? "",
            ]
            : [
                "Daemon disconnected", snapshot == nil ? "" : "Values are the last known ones",
                store.lastShmAgeLabel,
            ]
        let text = parts.filter { !$0.isEmpty }.joined(separator: " · ")
        let tone = !connected ? HudInk.critical(scheme)
            : (admission == .allow ? HudInk.secondary(scheme) : HudInk.warning(scheme))
        return Text(text)
            .font(CC.note.monospacedDigit())
            .foregroundStyle(tone)
            .lineLimit(3)
            .fixedSize(horizontal: false, vertical: true)
            .help(connected ? text : (store.lastDisconnectReason ?? text))
            .accessibilityLabel("Daemon status, all accounts")
            .accessibilityValue(text)
    }

    private var accountRow: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 14) {
                scopePicker
                scopeFacts.fixedSize()
                Spacer(minLength: 14)
                liveCli.fixedSize()
            }
            VStack(alignment: .leading, spacing: 7) {
                scopePicker
                HStack(spacing: 14) {
                    scopeFacts.fixedSize()
                    Spacer(minLength: 14)
                    liveCli.fixedSize()
                }
            }
            VStack(alignment: .leading, spacing: 7) {
                scopePicker
                scopeFacts
                liveCli
            }
        }
    }

    @ViewBuilder
    private var scopePicker: some View {
        let options = store.accountScopeOptions
        if options.isEmpty {
            Text("Account: \(store.enabledAccounts.first?.profile.displayLabel ?? "none")")
                .font(CC.strong)
                .foregroundStyle(HudInk.primary(scheme))
        } else {
            HStack(spacing: 8) {
                Text("Account").font(CC.body).foregroundStyle(HudInk.secondary(scheme))
                AccountScopeSwitch(options: options, selection: $store.selectedAccountId)
            }
        }
    }

    /// Values of the selection only. The footer has the totals of all accounts.
    private var scopeFacts: some View {
        let now = store.clockWallS
        var text = ""
        var risk = false
        if let account = store.displayedAccount {
            let monitor = account.scopedMonitor
            let current = monitor?.current(at: now, connected: connected)
            if let reading = current ?? monitor?.history.first {
                let age = CockpitFormatters.ageShort(UInt64(max(0, now - reading.observedWallS)))
                text = "\(CC.cu(reading.balanceMcu)) CU · \(CC.rate(reading.rateMcuH)) · "
                    + (current == nil ? "last known, \(age) ago" : "read \(age) ago")
            } else {
                text = "Balance unknown"
            }
            if let first = account.duplicateOfProfileId {
                text += " · duplicate of \(store.accountName(first))"
                risk = true
            }
            risk = risk || current == nil
        } else {
            let accounts = store.enabledAccounts.filter { $0.duplicateOfProfileId == nil }
            let current = accounts.filter {
                $0.scopedMonitor?.current(at: now, connected: connected) != nil
            }.count
            if accounts.count < store.enabledAccounts.count {
                let count = store.enabledAccounts.count
                text = "\(count) profiles · \(accounts.count) Google account\(accounts.count == 1 ? "" : "s") · \(current) current"
            } else {
                text = accounts.isEmpty ? "No enabled profiles" : "Current balances · \(current) of \(accounts.count)"
            }
            risk = current < accounts.count
        }
        return Text(text)
            .font(CC.body.monospacedDigit())
            .foregroundStyle(risk ? HudInk.warning(scheme) : HudInk.primary(scheme))
            .help(text)
            .accessibilityLabel("\(store.displayedAccount?.profile.alias ?? "All accounts") Colab balance")
            .accessibilityValue(text)
    }

    private var liveCli: some View {
        let live = store.enabledAccounts.first { $0.agy?.isActiveCliAccount == true }
        let name = live?.profile.alias ?? "not linked"
        return Text("Active agy CLI: \(name)\(connected ? "" : " (last known)")")
            .font(CC.note)
            .foregroundStyle(HudInk.muted(scheme))
            .help("The account selection does not change the active CLI. Change it under Accounts & Gates.")
    }

    // MARK: - Destinations

    private var tabBar: some View {
        ViewThatFits(in: .horizontal) {
            tabs(symbols: true)
            tabs(symbols: false)
        }
    }

    private func tabs(symbols: Bool) -> some View {
        HStack(spacing: 4) {
            ForEach(ControlCentreTab.allCases) { item in
                let selected = tab == item
                Button { tab = item } label: {
                    HStack(spacing: 6) {
                        if symbols { Image(systemName: item.symbol).accessibilityHidden(true) }
                        Text(item.title)
                        if needsAttention(item) {
                            QuietStatusDot(color: HudInk.warning(scheme), size: 6)
                        }
                    }
                    .font(CC.strong)
                    .foregroundStyle(selected ? HudInk.primary(scheme) : HudInk.secondary(scheme))
                    .padding(.horizontal, symbols ? 11 : 7)
                    .padding(.vertical, 6)
                    .overlay(alignment: .bottom) {
                        if selected {
                            Rectangle().fill(HudInk.accent(scheme)).frame(height: 2)
                                .matchedGeometryEffect(id: symbols, in: selection)
                        }
                    }
                    .fixedSize()
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .keyboardShortcut(KeyEquivalent(Character("\(item.rawValue + 1)")), modifiers: .command)
                .help("\(item.title) (⌘\(item.rawValue + 1))")
                .accessibilityAddTraits(selected ? .isSelected : [])
                .accessibilityValue(needsAttention(item) ? "Needs attention" : "")
                .accessibilityHint("Command \(item.rawValue + 1)")
            }
        }
        .animation(reduceMotion ? nil : HudMotion.selection, value: tab)
    }

    private func needsAttention(_ item: ControlCentreTab) -> Bool {
        guard let snapshot = store.snapshot else { return false }
        switch item {
        case .runtimes:
            return store.persistentStopAlert != nil
                || snapshot.stopTimelines.contains(where: \.manual_action_required)
        case .launch: return false
        case .budgets:
            return snapshot.reconciliationPending || snapshot.settlements.contains(where: \.holdsCharge)
        case .accounts:
            return snapshot.gates.contains { $0.status != .pass }
                || snapshot.doctor.checks.contains { !$0.ok }
                || snapshot.accounts.contains { $0.duplicateOfProfileId != nil }
        }
    }

    // MARK: - Global safety

    private var footer: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                fleetTotals
                // One fixed line, so that a message never moves the controls.
                Text(store.statusBanner ?? (connected ? "Stop All includes every profile and GCE build." : "Last known values. Reconnect before you use Stop All."))
                    .font(CC.note)
                    .foregroundStyle(
                        store.statusBanner == nil ? HudInk.muted(scheme) : HudInk.primary(scheme))
                    .lineLimit(1)
                    .help(store.statusBanner ?? "")
            }
            Spacer(minLength: 8)
            StopAllControl(store: store)
        }
    }

    private var fleetTotals: some View {
        let leases = store.snapshot?.runtimeLeases.filter { !$0.state.isTerminal }.count ?? 0
        let builds = store.gceStatus?.gce_leases.filter { !$0.state.isTerminal }.count
        var parts = store.snapshot == nil ? ["Runtimes unknown"] : ["\(leases) open runtime\(leases == 1 ? "" : "s")"]
        parts.append(builds.map { "\($0) GCE build\($0 == 1 ? "" : "s")" } ?? "GCE builds unknown")
        if let snapshot = store.snapshot {
            parts.append("\(CC.cu(snapshot.combinedRateMcuH)) of \(CC.rate(snapshot.maxCombinedRateMcuH))")
        }
        let text = "All accounts: " + parts.joined(separator: " · ")
        return Text(text)
            .font(CC.strong.monospacedDigit())
            .foregroundStyle(HudInk.primary(scheme))
            .lineLimit(2)
            .fixedSize(horizontal: false, vertical: true)
            .help(text)
    }

    @ViewBuilder
    private var content: some View {
        if let snapshot = store.snapshot {
            switch tab {
            case .runtimes: RuntimesStopView(store: store, snapshot: snapshot)
            case .launch:
                LaunchCalibrationView(
                    store: store, snapshot: snapshot, initialSleepPolicy: initialSleepPolicy)
            case .budgets: BudgetsSettlementsView(store: store, snapshot: snapshot)
            case .accounts: AccountsGatesView(store: store, snapshot: snapshot)
            }
        } else {
            VStack(alignment: .leading, spacing: 8) {
                Text("No daemon data yet")
                    .font(CC.heading)
                    .foregroundStyle(HudInk.primary(scheme))
                    .accessibilityAddTraits(.isHeader)
                CCNote("The Control Centre shows runtimes, budgets and accounts after the daemon answers.")
                Button("Start Daemon") { store.startDaemon() }
                    .buttonStyle(CCButtonStyle(role: .focal))
            }
        }
    }
}
