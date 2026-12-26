import AppKit
import SwiftUI
import UltraCockpitCore

/// Both panel sizes must agree when a stop needs the operator's attention.
struct RuntimeStopStatus {
    let issue: StopTimelineView?
    let inFlight: Bool
    var buttonTitle: String { inFlight ? "Stopping…" : (issue == nil ? "Stop" : "Retry Stop") }
    var warning: String? {
        issue.map { "Stop not confirmed · \($0.attempts) attempt\($0.attempts == 1 ? "" : "s")" }
    }
    @MainActor
    init(_ lease: RuntimeLeaseV4View, store: CockpitStore) {
        issue = store.snapshot?.stopTimelines.first { $0.lease_id == lease.lease_id && $0.manual_action_required }
        inFlight = store.stoppingLeaseIds.contains(lease.lease_id)
    }
}

/// The open runtimes of the selection with their controls, then the progress of each stop.
struct RuntimesStopView: View {
    let store: CockpitStore
    let snapshot: CockpitSnapshot
    @State private var noteRequest: AuditNoteRequest?
    @Environment(\.colorScheme) private var scheme

    private var allOpen: [RuntimeLeaseV4View] { snapshot.runtimeLeases.filter { !$0.state.isTerminal } }
    private var urgent: [StopTimelineView] { snapshot.stopTimelines.filter(\.manual_action_required) }
    private var open: [RuntimeLeaseV4View] {
        let rows = allOpen.filter { store.isInScope($0.profile_id) }
        let ids = Set(urgent.map(\.lease_id))
        guard !ids.isEmpty else { return rows }
        return rows.filter { ids.contains($0.lease_id) } + rows.filter { !ids.contains($0.lease_id) }
    }
    private var allGce: [GceLeaseView] { (store.gceStatus?.gce_leases ?? []).filter { !$0.state.isTerminal } }
    private var openGce: [GceLeaseView] { allGce.filter { store.isInScope($0.profile_id) } }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            ForEach(urgent, id: \.lease_id) { timeline($0) }
            if !openGce.isEmpty && open.isEmpty { gceLeasesSection }
            leases
            if snapshot.stopTimelines.count > urgent.count { timelines }
            if openGce.isEmpty || !open.isEmpty { gceLeasesSection }
        }
        .onAppear { Task { await store.refreshGceStatus() } }
        .sheet(item: $noteRequest) { AuditNoteSheet(request: $0) }
    }

    // MARK: - Open runtimes

    private var leases: some View {
        CCSection(title: "Open runtimes", note: "\(store.scopeName) · CU is compute units") {
            VStack(alignment: .leading, spacing: 12) {
                if open.isEmpty {
                    CCNote(
                        allOpen.isEmpty ? "The ledger has no open runtime."
                            : "\(store.scopeName) has no open runtime.")
                } else {
                    CCRecords(
                        rows: open, id: { $0.lease_id }, title: "Runtime",
                        columns: ["CU/h", "Reserved CU", "Deadline"], metrics: metrics,
                        identity: identity, actions: actions)
                }
                let hidden = allOpen.count - open.count
                if hidden > 0 {
                    CCOtherAccounts(text: "\(hidden) more open in other accounts.", store: store)
                }
            }
        }
    }

    private func metrics(_ lease: RuntimeLeaseV4View) -> [CCMetric] {
        [
            CCMetric(name: "CU/h", value: CC.cu(lease.rate_max_mcu_h)),
            CCMetric(name: "Reserved CU", value: CC.cu(lease.reserved_mcu)),
            CCMetric(
                name: "Deadline",
                value: lease.release_confirmed_wall_s == nil
                    ? CC.countdown(to: lease.deadline_wall_s, now: store.clockWallS) : "—"),
        ]
    }

    private func identity(_ lease: RuntimeLeaseV4View) -> some View {
        let stop = RuntimeStopStatus(lease, store: store)
        let state = stop.warning ?? lease.state.plainLabel
        let risky = stop.issue != nil || lease.quarantined || lease.state.blocksNewAdmission
        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                QuietStatusDot(
                    color: risky ? HudInk.warning(scheme)
                        : (lease.state == .active ? HudInk.accent(scheme) : HudInk.muted(scheme)),
                    outlined: lease.state != .active)
                    .accessibilityHidden(true)
                Text(SafetyEngine.hardwareLabel(lease.hardware_key))
                    .font(CC.strong)
                    .foregroundStyle(HudInk.primary(scheme))
                Text(state + (lease.quarantined ? " · quarantined" : ""))
                    .font(CC.body)
                    .foregroundStyle(risky ? HudInk.warning(scheme) : HudInk.secondary(scheme))
            }
            Text("\(store.accountName(lease.profile_id)) · \(lease.owner_id) · \(lease.job_label)")
                .font(CC.body)
                .foregroundStyle(HudInk.primary(scheme))
            Text("\(CC.workload(lease.workload)) · \(CC.sleep(lease.sleep_policy)) · \(lease.lease_id)")
                .font(CC.note)
                .foregroundStyle(
                    lease.sleep_policy == .keepRunning ? HudInk.warning(scheme) : HudInk.muted(scheme))
                .truncationMode(.middle)
                .textSelection(.enabled)
            connection(lease)
        }
        .lineLimit(1)
        .help("\(lease.owner_id) · \(lease.job_label)\n\(lease.lease_id)")
    }

    private func actions(_ lease: RuntimeLeaseV4View) -> some View {
        let stop = RuntimeStopStatus(lease, store: store)
        let connected = store.activeConnectionsByLeaseId[lease.lease_id] != nil
        let attachable = lease.state == .active && lease.stop_requested_wall_s == nil && !lease.quarantined
        return VStack(alignment: .trailing, spacing: 6) {
            HStack(spacing: 6) {
                if connected {
                    Button("Disconnect") {
                        store.disconnect(
                            leaseId: lease.lease_id,
                            connectionId: store.activeConnectionsByLeaseId[lease.lease_id]?.local_session_id)
                    }
                    .buttonStyle(CCButtonStyle())
                    .accessibilityLabel("Disconnect runtime \(lease.lease_id)")
                    .accessibilityHint("Closes the local proxy. The Colab runtime continues to run.")
                } else if attachable {
                    Button("Connect") {
                        Task { await store.connectRuntime(leaseId: lease.lease_id) }
                    }
                    .buttonStyle(CCButtonStyle())
                    .disabled(store.isControlBusy || !store.daemonConnected)
                    .accessibilityLabel("Connect to runtime \(lease.lease_id)")
                }
                Button(stop.buttonTitle) {
                    store.stopSelected(
                        leaseIds: [lease.lease_id], reason: "Operator stop from the Control Centre")
                }
                .buttonStyle(CCButtonStyle(role: .destructive))
                // The provider already confirmed the release of such a lease.
                .disabled(stop.inFlight || lease.release_confirmed_wall_s != nil)
                .accessibilityLabel("\(stop.buttonTitle), runtime \(lease.lease_id)")
                .accessibilityHint("Sends the stop immediately, without a prompt.")
            }
            if SafetyEngine.mayConfirmAbsent(lease) {
                Button("Confirm absent…") { noteRequest = absentRequest(lease) }
                    .buttonStyle(CCButtonStyle())
                    .accessibilityLabel("Confirm that runtime \(lease.lease_id) does not exist")
            }
        }
    }

    @ViewBuilder
    private func connection(_ lease: RuntimeLeaseV4View) -> some View {
        if let connection = store.activeConnectionsByLeaseId[lease.lease_id] {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Text(connection.loopback_url)
                        .font(CC.code)
                        .foregroundStyle(HudInk.primary(scheme))
                        .truncationMode(.middle)
                        .textSelection(.enabled)
                        .help(connection.loopback_url)
                        .accessibilityLabel("Local Jupyter address")
                        .accessibilityValue(connection.loopback_url)
                    Button("Copy") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(connection.loopback_url, forType: .string)
                    }
                    .buttonStyle(CCButtonStyle())
                    .accessibilityLabel("Copy address")
                }
                CCNote("Disconnect closes the local proxy. Compute charges continue.")
                    .lineLimit(nil)
            }
            .padding(.top, 3)
        }
    }

    private func absentRequest(_ lease: RuntimeLeaseV4View) -> AuditNoteRequest {
        let explanation = lease.quarantined
            ? "First check Google Colab for quarantined lease \(lease.lease_id). Confirming absence releases this upgraded lease after Touch ID and clears its hold when no other lease is open."
            : "First check Google Colab for lease \(lease.lease_id). The daemon accepts this only after an unclear create, a quiet time and two absence checks. The lease then waits for settlement, so a charge still appears."
        return AuditNoteRequest(
            id: "absent-" + lease.lease_id,
            title: "Confirm that the runtime does not exist",
            explanation: explanation,
            confirm: "Confirm with Touch ID"
        ) { note in
            await store.confirmAmbiguousAbsent(leaseId: lease.lease_id, note: note)
        }
    }

    private var gceLeasesSection: some View {
        CCSection(title: "GCE ISO builds", note: store.scopeName) {
            if store.daemonConnected && store.gceStatus != nil {
                Button("Refresh") { Task { await store.refreshGceStatus() } }
                    .buttonStyle(CCButtonStyle())
            }
        } content: {
            VStack(alignment: .leading, spacing: 12) {
                if store.gceStatus == nil {
                    CCAlert(
                        title: "GCE status unavailable",
                        message: store.daemonConnected ? "Refresh GCE before you confirm Stop All." : "Reconnect to the daemon to check GCE builds.",
                        tone: HudInk.warning(scheme))
                } else if openGce.isEmpty {
                    CCNote("No open GCE build VM.")
                } else {
                    CCRecords(
                        rows: openGce, id: { $0.lease_id }, title: "Build", columns: ["Reserved USD"],
                        metrics: {
                            [CCMetric(
                                name: "Reserved USD",
                                value: String(format: "$%.2f", Double($0.reserved_uusd) / 1_000_000.0))]
                        },
                        identity: { lease in
                            VStack(alignment: .leading, spacing: 2) {
                                Text("\(lease.machine_type) · \(lease.state.shortLabel.lowercased())")
                                    .font(CC.strong)
                                    .foregroundStyle(HudInk.primary(scheme))
                                Text("\(store.accountName(lease.profile_id)) · \(lease.owner_id) · \(lease.build_id)")
                                    .font(CC.body)
                                    .foregroundStyle(HudInk.primary(scheme))
                                Text("\(lease.instance_name) · \(lease.zone) · \(CC.sleep(lease.sleep_policy))")
                                    .font(CC.note)
                                    .foregroundStyle(HudInk.muted(scheme))
                            }
                            .lineLimit(1)
                            .help("\(lease.build_id)\n\(lease.instance_name)")
                        },
                        actions: { lease in
                            Button("Stop") {
                                Task { await store.stopGceBuilds(leaseIds: [lease.lease_id], reason: "Control Centre GCE stop") }
                            }
                            .buttonStyle(CCButtonStyle(role: .destructive))
                            .disabled(lease.release_confirmed_wall_s != nil)
                            .accessibilityLabel("Stop GCE build \(lease.build_id)")
                        })
                }
                let hidden = allGce.count - openGce.count
                if hidden > 0 {
                    CCOtherAccounts(text: "\(hidden) more open in other accounts.", store: store)
                }
            }
        }
    }

    // MARK: - Stop timelines

    /// A timeline has no account. A lease or a settlement gives it, if the ledger still has one.
    private func profile(of leaseId: String) -> String? {
        snapshot.runtimeLeases.first { $0.lease_id == leaseId }?.profile_id
            ?? snapshot.settlements.first { $0.lease_id == leaseId }?.profile_id
    }

    private var timelines: some View {
        // Manual stops already appear above the table in every profile.
        let remaining = snapshot.stopTimelines.filter { !$0.manual_action_required }
        let shown = remaining.filter { item in profile(of: item.lease_id).map(store.isInScope) ?? true }
        func isDone(_ item: StopTimelineView) -> Bool {
            !item.manual_action_required && item.events.contains { $0.stage == .settlementResolved }
        }
        let done = shown.filter(isDone)
        let running = shown.filter { !isDone($0) }
        let hidden = remaining.count - shown.count
        return CCSection(
            title: "Stop progress",
            note: "\(store.scopeName) · each stage shows only its own recorded evidence"
        ) {
            VStack(alignment: .leading, spacing: 16) {
                if running.isEmpty && urgent.isEmpty { CCNote("No stop is in progress.") }
                ForEach(running, id: \.lease_id) { timeline($0) }
                if !done.isEmpty {
                    CCDisclosure(title: "\(done.count) settled stop\(done.count == 1 ? "" : "s")") {
                        ForEach(done, id: \.lease_id) { timeline($0) }
                    }
                }
                if hidden > 0 {
                    CCOtherAccounts(text: "\(hidden) more in other accounts.", store: store)
                }
            }
        }
    }

    private static let stages: [(StopStage, String)] = [
        (.stopRequested, "Stop requested"),
        (.stopRecorded, "Stop recorded"),
        (.providerAccepted, "Provider accepted"),
        (.removalConfirmed, "Removal confirmed"),
        (.postCooldownObserved, "After-cooldown read"),
        (.settlementResolved, "Settlement resolved"),
    ]

    private func timeline(_ timeline: StopTimelineView) -> some View {
        let elapsed = max(0, store.clockWallS - snapshot.capturedWallS)
        var facts = ["\(timeline.attempts) stop attempt\(timeline.attempts == 1 ? "" : "s")"]
        if let remaining = timeline.cooldown_remaining_s {
            let left = max(0, Int64(remaining) - elapsed)
            facts.append(left > 0 ? "cooldown \(CC.duration(left)) left" : "cooldown complete")
        }
        return VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 8) {
                Text(profile(of: timeline.lease_id).map(store.accountName) ?? "Account not recorded")
                    .font(CC.strong)
                    .foregroundStyle(HudInk.primary(scheme))
                Text(timeline.lease_id)
                    .font(CC.code)
                    .foregroundStyle(HudInk.secondary(scheme))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text(facts.joined(separator: " · "))
                    .font(CC.note.monospacedDigit())
                    .foregroundStyle(HudInk.muted(scheme))
            }
            .accessibilityElement(children: .combine)
            .accessibilityAddTraits(.isHeader)
            HStack(alignment: .top, spacing: 8) {
                ForEach(Self.stages, id: \.0) { stage, name in
                    let at = timeline.events.first { $0.stage == stage }?.wall_s
                    let unaccepted = stage == .providerAccepted && at == nil
                        && timeline.provider_acceptance_not_observed
                    VStack(alignment: .leading, spacing: 2) {
                        Rectangle()
                            .fill(at == nil ? HudInk.divider(scheme) : HudInk.primary(scheme))
                            .frame(height: at == nil ? 1 : 2)
                            // A fixed slot keeps the labels of all stages on one line.
                            .frame(height: 2, alignment: .bottom)
                        Text(name)
                            .font(CC.note)
                            .foregroundStyle(HudInk.muted(scheme))
                            .lineLimit(2, reservesSpace: false)
                        Text(unaccepted ? "Not observed (HTTP 404)" : CC.time(at))
                            .font(CC.body.monospacedDigit())
                            .foregroundStyle(unaccepted ? HudInk.warning(scheme) : HudInk.primary(scheme))
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel(name)
                    .accessibilityValue(
                        unaccepted ? "Provider acceptance not observed"
                            : (at == nil ? "Not reached" : CC.time(at)))
                }
            }
            if timeline.manual_action_required && store.persistentStopAlert?.contains(timeline.lease_id) != true {
                CCNote("Check this runtime in Google Colab. The daemon cannot confirm the stop.",
                       tone: HudInk.critical(scheme))
            }
        }
    }
}

/// The stop of every open runtime and GCE build. It always reads the unfiltered ledger, so the
/// account selection cannot change its targets.
struct StopAllControl: View {
    let store: CockpitStore
    @State private var frozen: FrozenStopAll?

    private var target: FrozenStopAll? {
        store.snapshot.flatMap {
            SafetyEngine.freezeStopAll($0, gceLeases: store.gceStatus?.gce_leases ?? [])
        }
    }

    var body: some View {
        HStack(spacing: 8) {
            if store.daemonConnected && store.gceStatus == nil {
                Button("Refresh GCE") { Task { _ = await store.refreshGceStatus() } }
                    .buttonStyle(CCButtonStyle())
            }
            Button("Stop All…", systemImage: "stop.circle") { frozen = target }
                .buttonStyle(CCButtonStyle(role: .destructive))
                .disabled(target == nil || !store.daemonConnected)
                .help("Review and stop every open runtime of all accounts")
                .accessibilityHint("Shows the exact runtimes before the stop is sent.")
        }
        .sheet(
            isPresented: Binding(get: { frozen != nil }, set: { if !$0 { frozen = nil } })
        ) {
            StopAllSheet(store: store, frozen: $frozen)
        }
    }
}

struct StopAllSheet: View {
    let store: CockpitStore
    @Binding var frozen: FrozenStopAll?
    @State private var reason = "Operator stop all from the Control Centre"

    var body: some View {
        // Read the live snapshot here: a sheet can keep the values that it opened with.
        // A daemon restart clears it. The sheet then keeps Cancel and locks the stop.
        if let frozen {
            let live = store.snapshot
            let liveGce = store.gceStatus?.gce_leases ?? []
            let drift = live.map { SafetyEngine.stopAllDrift(frozen, $0, gceLeases: liveGce) }
            let changed = drift?.isEmpty == false
            VStack(alignment: .leading, spacing: 10) {
                Text("Stop \(frozen.leaseIds.count) runtime\(frozen.leaseIds.count == 1 ? "" : "s") across all accounts?")
                    .font(CC.heading)
                    .accessibilityAddTraits(.isHeader)
                CCNote("The account selection does not limit this stop. The daemon stops exactly these leases. It refuses the request if the open set differs.")
                ScrollView {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(frozen.lines, id: \.self) { line in
                            Text(line)
                                .font(CC.code)
                                .textSelection(.enabled)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 160)
                CCRule()
                TextField("Reason", text: $reason)
                    .textFieldStyle(.roundedBorder)
                    .font(CC.body)
                    .accessibilityLabel("Stop reason")
                if live == nil || !store.daemonConnected {
                    CCAlert(
                        title: "The open runtimes are unknown",
                        message: "The daemon sent no current ledger. Wait for it, or cancel.")
                } else if let drift, changed {
                    CCAlert(
                        title: "The open runtimes changed",
                        message: [
                            drift.added.isEmpty ? nil : "New: \(drift.added.joined(separator: ", "))",
                            drift.removed.isEmpty ? nil : "Gone: \(drift.removed.joined(separator: ", "))",
                        ].compactMap { $0 }.joined(separator: "\n"))
                } else if store.gceStatus == nil {
                    CCAlert(
                        title: "GCE status unavailable",
                        message: "Refresh GCE status before confirming Stop All.")
                }
                HStack {
                    Spacer()
                    Button("Cancel") { self.frozen = nil }
                        .buttonStyle(CCButtonStyle())
                        .keyboardShortcut(.cancelAction)
                    if store.daemonConnected && store.gceStatus == nil {
                        Button("Refresh GCE") {
                            Task { _ = await store.refreshGceStatus() }
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                    } else if let live, store.canConfirmStopAll, changed {
                        Button("Review again") {
                            self.frozen = SafetyEngine.freezeStopAll(live, gceLeases: liveGce)
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                    }
                    Button("Stop \(frozen.leaseIds.count) runtime\(frozen.leaseIds.count == 1 ? "" : "s")") {
                        store.stopAllConfirmed(
                            expectedLeaseIds: frozen.leaseIds,
                            reason: reason.isEmpty ? "Operator stop all" : reason)
                        self.frozen = nil
                    }
                    .buttonStyle(CCButtonStyle(role: .destructive))
                    .disabled(changed || !store.canConfirmStopAll)
                }
            }
            .padding(20)
            .frame(width: 520)
        }
    }
}

private extension LeaseState {
    var plainLabel: String {
        switch self {
        case .reserved: "Reserved"
        case .starting: "Starting"
        case .active: "Active"
        case .unknown: "State unknown"
        case .stopRequested: "Stopping"
        case .releaseConfirmed: "Release confirmed"
        case .settling: "Settling"
        case .released: "Released"
        case .voided: "Voided"
        }
    }
}
