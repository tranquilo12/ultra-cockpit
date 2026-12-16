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
}

/// The companion window: one spine with a status line, four tabs and the current section.
struct ControlCentreView: View {
    @Bindable var store: CockpitStore
    @State private var tab: ControlCentreTab
    private let initialSleepPolicy: SleepPolicy
    @Environment(\.colorScheme) private var scheme

    /// The window always opens with the defaults. The offscreen renderer selects other states.
    init(
        store: CockpitStore, initialTab: ControlCentreTab = .runtimes,
        initialSleepPolicy: SleepPolicy = .stopOnSleep
    ) {
        self.store = store
        _tab = State(initialValue: initialTab)
        self.initialSleepPolicy = initialSleepPolicy
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            statusLine
                .padding(.horizontal, 20)
                .padding(.top, 12)
                .padding(.bottom, 8)
            tabBar
                .padding(.horizontal, 20)
            CCRule()
            if let alert = store.persistentStopAlert {
                CCAlert(title: "Stop alert", message: alert) { store.dismissStopAlert() }
                    .padding(.horizontal, 20)
                    .padding(.vertical, 10)
                CCRule()
            }
            ScrollView {
                content
                    .padding(.horizontal, 20)
                    .padding(.top, 11)
                    .padding(.bottom, 16)
                    .frame(maxWidth: .infinity, alignment: .topLeading)
            }
            // Outside the scroll view: a scrolled row never touches the rule under the tabs.
            .padding(.top, 5)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(Color(nsColor: .windowBackgroundColor))
    }

    private var statusLine: some View {
        let snapshot = store.snapshot
        let connected = store.daemonConnected && (snapshot?.daemonConnected ?? false)
        let parts: [String] = connected
            ? [
                "Daemon connected",
                "Admission \(snapshot?.admissionState.rawValue ?? "unknown")",
                store.ledgerAgeKnown
                    ? "Balance read \(CockpitFormatters.ageShort(store.effectiveLedgerAgeS)) ago"
                    : "Balance age unknown",
                snapshot?.admissionReason ?? "",
            ]
            : ["Daemon disconnected", "Values are the last known ones", store.lastDisconnectReason ?? ""]
        let text = parts.filter { !$0.isEmpty }.joined(separator: "  ·  ")
        return VStack(alignment: .leading, spacing: 2) {
            Text(text)
                .font(CC.note.monospacedDigit())
                .foregroundStyle(connected ? HudInk.muted(scheme) : HudInk.critical(scheme))
                .lineLimit(1)
                .help(text)
                .accessibilityLabel("Daemon status")
                .accessibilityValue(text)
            // One fixed line, so that a message never moves the content below it.
            Text(store.statusBanner ?? " ")
                .font(CC.body)
                .foregroundStyle(HudInk.primary(scheme))
                .lineLimit(1)
                .help(store.statusBanner ?? "")
                .accessibilityHidden(store.statusBanner == nil)
        }
    }

    private var tabBar: some View {
        HStack(spacing: 18) {
            ForEach(ControlCentreTab.allCases) { item in
                Button {
                    tab = item
                } label: {
                    VStack(spacing: 4) {
                        Text(item.title)
                            .font(tab == item ? CC.strong : CC.body)
                            .foregroundStyle(tab == item ? HudInk.primary(scheme) : HudInk.secondary(scheme))
                        Rectangle()
                            .fill(tab == item ? HudInk.accent(scheme) : .clear)
                            .frame(height: 2)
                    }
                    .fixedSize()
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .keyboardShortcut(KeyEquivalent(Character("\(item.rawValue + 1)")), modifiers: .command)
                .help("\(item.title) (⌘\(item.rawValue + 1))")
                .accessibilityAddTraits(tab == item ? .isSelected : [])
                .accessibilityHint("Command \(item.rawValue + 1)")
            }
            Spacer(minLength: 0)
        }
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
                    .accessibilityAddTraits(.isHeader)
                CCNote("The Control Centre shows runtimes, budgets and accounts after the daemon answers.")
                Button("Start Daemon") { store.startDaemon() }
                    .buttonStyle(CCButtonStyle(role: .focal))
            }
        }
    }
}
